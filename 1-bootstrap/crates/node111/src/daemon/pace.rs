//! How often something a stranger can cause makes this node do work (`os/plan/cross-layer/security.md`
//! S5, S8): a change of the network starts a round with the carrier's server (`daemon/carrier`), an
//! attribution of the link to the home hub asks the hub for an update (`daemon/updater/hub.rs`).
//!
//! Neither is a secret or a privilege. Whoever is on the LAN makes a change of the network with a router
//! advertisement or a DHCP answer, and breaks a link that then attributes again, as often as they like;
//! the work is a TLS request over the owner's data plan, or a release downloaded in vain. So the first
//! one gets its round at once, and the next ones wait: [`Pace::ask`] says how long. The wait doubles
//! with each round that cost traffic for nothing and halves with each that moved something, between the
//! two bounds; after four times the longer one without a round it is the shorter one again. A round that
//! sent nothing (no route yet, a refusal) cost nothing: the change that brings the route back waits only
//! the shorter one, from the start of that round and at most to its end. A change that waited still gets
//! its round, so the last one of a burst is never lost.
//!
//! What a person asks for, a message to send and the hub's own coarse poll are not asked here.

use std::time::Duration;

#[derive(Debug)]
pub(crate) struct Pace {
    shortest: Duration,
    longest: Duration,
    wait: Duration,
    /// From the last round to the next: `wait`, or `shortest` after one that sent nothing.
    gap: Duration,
    /// When the last round started, on `CLOCK_BOOTTIME`: a night asleep is a wait too.
    last: Option<Duration>,
}

impl Pace {
    pub(crate) fn new((shortest, longest): (Duration, Duration)) -> Pace {
        Pace {
            shortest,
            longest,
            wait: shortest,
            gap: shortest,
            last: None,
        }
    }

    /// A change at `now`: `None` starts its round, which is counted from here; otherwise the time
    /// until it may.
    pub(crate) fn ask(&mut self, now: Duration) -> Option<Duration> {
        if let Some(last) = self.last {
            let gone = now.saturating_sub(last);
            if gone < self.gap {
                return Some(self.gap - gone);
            }
            if gone >= self.longest * 4 {
                self.wait = self.shortest;
            }
        }
        self.last = Some(now);
        self.gap = self.wait;
        None
    }

    /// The round a change started has ended; `sent`: bytes passed, `moved`: something came or went.
    pub(crate) fn ended(&mut self, sent: bool, moved: bool) {
        if !sent {
            self.gap = self.shortest;
            return;
        }
        self.wait = match moved {
            true => self.wait / 2,
            false => self.wait * 2,
        }
        .clamp(self.shortest, self.longest);
        self.gap = self.wait;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);
    const DAY: u32 = 86_400;

    fn pace() -> Pace {
        Pace::new((S * 5, S * 900))
    }

    /// The rounds of `secs` seconds of changes, one wherever `at` says so.
    fn rounds(p: &mut Pace, from: u32, secs: u32, at: impl Fn(u32) -> bool, moved: bool) -> u32 {
        let mut n = 0;
        for t in from..from + secs {
            if at(t) && p.ask(S * t).is_none() {
                p.ended(true, moved);
                n += 1;
            }
        }
        n
    }

    /// Whatever the rhythm of the changes, a day of them costs a bounded number of requests.
    #[test]
    fn a_day_of_changes_is_a_few_rounds() {
        assert_eq!(rounds(&mut pace(), 0, 3_600, |_| true, false), 10);
        for every in [1, 2, 5, 11, 60, 600, 1_000, 3_601] {
            let n = rounds(&mut pace(), 0, DAY, |t| t % every == 0, false);
            assert!(n <= 105, "a change every {every} s: {n} rounds");
        }
        // Bursts with the pause after which the wait is short again.
        for burst in [30, 300, 640, 1_300] {
            let n = rounds(&mut pace(), 0, DAY, |t| t % (burst + 3_600) < burst, false);
            assert!(n <= 170, "bursts of {burst} s: {n} rounds");
        }
    }

    #[test]
    fn a_change_that_comes_too_early_is_told_when() {
        let mut p = pace();
        assert_eq!(p.ask(S * 100), None);
        assert_eq!(p.ask(S * 101), Some(S * 4));
        p.ended(true, false);
        assert_eq!(p.ask(S * 101), Some(S * 9));
        assert_eq!(p.ask(S * 110), None);
        // A clock that went back is no way around it.
        assert_eq!(p.ask(S * 3), Some(S * 10));
    }

    #[test]
    fn rounds_that_bring_something_keep_the_wait_short() {
        let mut p = pace();
        assert_eq!(rounds(&mut p, 0, 60, |_| true, true), 12);
        rounds(&mut p, 60, 600, |_| true, false);
        let long = p.wait;
        p.ended(true, true);
        assert_eq!(p.wait, long / 2);
        // An hour without a round, asleep or not, and the next two changes are quick ones.
        let t = 660 + 3_600 + 900;
        assert_eq!(p.ask(S * t), None);
        p.ended(true, false);
        assert_eq!(p.ask(S * (t + 10)), None);
    }

    /// A link that goes for ten seconds every 50 minutes, with nothing to carry: the change that
    /// takes the route away starts a round that sends nothing, and the one that brings it back is
    /// not made to wait for it.
    #[test]
    fn a_route_that_comes_back_is_asked_soon() {
        let mut p = pace();
        for k in 0..30 {
            let gone = S * (3_000 * k);
            assert_eq!(p.ask(gone), None, "{k}");
            p.ended(false, false);
            assert_eq!(p.ask(gone + S * 10), None, "{k}");
            p.ended(true, false);
        }
        // Sent or not, changes one after the other have the shorter wait between them.
        let t = S * 200_000;
        assert_eq!(p.ask(t), None);
        p.ended(false, false);
        assert_eq!(p.ask(t + S * 2), Some(S * 3));
    }
}
