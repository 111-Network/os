//! Probation journal (`state/update.json`, root-written 0644) — the update actor
//! that survives restarts. The root helper writes it BEFORE flipping `current`;
//! `update-guard` (ExecStartPre, root) reverts expired unconfirmed probations.
//!
//! **What a probation is measured with.** Not the wall clock: whoever answers the node's NTP can step
//! it, and a board without one starts with a stale time. The journal carries the boot and the
//! `CLOCK_MONOTONIC` second it was written at ([`Awake`]), which nobody sets and which stands still
//! while the machine sleeps. The probation is over after [`PROBATION_SECS`] of one boot, or at the
//! guard's first start of boot number [`PROBATION_BOOTS`] after the first: a time does not reach from
//! one boot into the next, so each new boot begins the seconds again and is counted
//! ([`Journal::start`]). `deadline_epoch` is asked only where the seconds cannot be told: one of the two
//! has no [`Awake`], or this boot could not be written down. They pass while the unit is stopped too: a
//! release stopped by hand before it was confirmed, and started more than 600 s later, is reverted.
//!
//! **What ends one well.** The daemon's signal that it was green for its 60 s, however late and
//! whatever any clock says ([`Signal`], [`Watch`]): it names the release it is about, so what a release
//! said of itself never confirms, or takes back, the next one.

use crate::daemon::updater::fetch::{read_boot_id, BOOT_ID_PATH};
use crate::install::layout::discard;
use crate::util::{clock, fs::read_regular};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant};

/// A point on the clock nobody sets: the kernel's boot id and `CLOCK_MONOTONIC`'s seconds in it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Awake {
    pub boot_id: String,
    pub mono_s: u64,
}

impl Awake {
    /// `None` where the kernel tells one of the two not.
    fn now() -> Option<Awake> {
        Some(Awake {
            boot_id: read_boot_id(Path::new(BOOT_ID_PATH))?,
            mono_s: clock::awake()?.as_secs(),
        })
    }

    /// The seconds since `earlier`; `None` when it is of another boot.
    fn since(&self, earlier: &Awake) -> Option<u64> {
        (self.boot_id == earlier.boot_id)
            .then(|| self.mono_s.checked_sub(earlier.mono_s))
            .flatten()
    }
}

/// When a pass of the helper or the guard runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Now {
    /// The wall clock, seconds since 1970.
    pub epoch: u64,
    pub awake: Option<Awake>,
}

impl Now {
    pub fn read() -> Now {
        Now {
            epoch: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            awake: Awake::now(),
        }
    }
}

/// The wall clock alone: a machine that tells no boot id.
impl From<u64> for Now {
    fn from(epoch: u64) -> Now {
        Now { epoch, awake: None }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Journal {
    pub schema: u32,
    pub pending: bool,
    /// Calver being tried.
    pub version: String,
    /// Calver to revert to.
    pub previous: String,
    /// The wall clock's end of the window: the only one an older guard knows (module doc).
    pub deadline_epoch: u64,
    pub health_confirmed: bool,
    /// Where the seconds of this boot are counted from (module doc). Additive: absent in a journal of
    /// an older helper, and unread by an older guard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Awake>,
    /// The boots this probation has seen after its first; `u32::MAX` once the revert is decided.
    #[serde(default)]
    pub boots: u32,
}

impl Journal {
    /// The journal of a flip from `previous` to `version`.
    pub fn begin(version: &str, previous: &str, now: &Now) -> Journal {
        Journal {
            schema: 1,
            pending: true,
            version: version.to_string(),
            previous: previous.to_string(),
            deadline_epoch: now.epoch.saturating_add(PROBATION_SECS),
            since: now.awake.clone(),
            ..Journal::default()
        }
    }

    /// Whether the daemon's health still has to be shown.
    pub fn open(&self) -> bool {
        self.pending && !self.health_confirmed
    }

    /// One start of the unit at `now`: in a new boot the seconds begin again. Whether that changed the
    /// journal, which is then to be written.
    pub fn start(&mut self, now: &Now) -> bool {
        let Some(at) = &now.awake else { return false };
        if self
            .since
            .as_ref()
            .is_some_and(|from| at.since(from).is_some())
        {
            return false;
        }
        self.boots = self.boots.saturating_add(u32::from(self.since.is_some()));
        self.since = Some(at.clone());
        true
    }

    /// Whether the probation has had its time so many `times` over (module doc).
    pub fn over(&self, now: &Now, times: u32) -> bool {
        let spent = self
            .since
            .as_ref()
            .zip(now.awake.as_ref())
            .and_then(|(from, at)| at.since(from));
        self.boots >= PROBATION_BOOTS * times
            || match spent {
                Some(s) => s > PROBATION_SECS * u64::from(times),
                None => {
                    let more = PROBATION_SECS * u64::from(times.saturating_sub(1));
                    now.epoch > self.deadline_epoch.saturating_add(more)
                }
            }
    }

    /// It is over, in every later boot too: a power cut in the middle of the revert is no new chance
    /// on stores that are half put back. Whether that changed the journal, which is then to be written.
    pub fn decide(&mut self) -> bool {
        std::mem::replace(&mut self.boots, u32::MAX) != u32::MAX
    }

    /// Missing file → `Ok(None)`; corrupt → Err, and as root one that is not root's own too
    /// (`install::layout::read_roots_file`).
    pub fn read(path: &std::path::Path) -> anyhow::Result<Option<Self>> {
        let Some(bytes) = crate::install::layout::read_roots_file(path, 4096)? else {
            return Ok(None);
        };
        let journal: Journal = serde_json::from_slice(&bytes)
            .map_err(|e| anyhow::anyhow!("corrupt probation journal {}: {e}", path.display()))?;
        anyhow::ensure!(
            journal.schema == 1,
            "journal schema {} unsupported",
            journal.schema
        );
        Ok(Some(journal))
    }

    /// Atomic write; root-only caller.
    pub fn write(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let json = serde_json::to_vec_pretty(self)?;
        crate::util::fs::atomic_write(path, &json, 0o644)
    }

    /// Clear the journal (probation finalized or reverted): write a non-pending
    /// tombstone (kept for forensics) rather than unlinking.
    pub fn clear(path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(mut j) = Self::read(path)? {
            j.pending = false;
            j.write(path)?;
        }
        Ok(())
    }
}

/// Probation window: from flip to confirmed-sustained health (spec: the health
/// checklist must hold across the window; watchdog kills during probation
/// count as probation failures).
pub const PROBATION_SECS: u64 = 600;

/// A release that no boot of so many got to 60 s of health is reverted, however short they were: it
/// may be what ends them.
pub const PROBATION_BOOTS: u32 = 4;

/// So many times its time a release has whose daemon said that it is healthy and whose word nobody took.
/// The daemon says it again every minute, so by then the root helper does not run, and with it no later
/// update would, or it cannot write the journal (a full disk).
pub const UNHEARD_TIMES: u32 = 2;

/// How long one health has to last to be told.
const SUSTAINED: Duration = Duration::from_secs(60);

/// The daemon's look at its own health while its release is on probation.
#[derive(Debug, Default)]
pub struct Watch {
    /// The health it saw last, and since when.
    since: Option<(bool, Instant)>,
}

impl Watch {
    /// One look at `now`; the signal to send, again after every further 60 s of the same health. None of
    /// a journal that is not about `release`, the one that runs.
    pub fn look(
        &mut self,
        journal: Option<&Journal>,
        release: &str,
        green: bool,
        now: Instant,
    ) -> Option<Signal> {
        if !journal.is_some_and(|j| j.open() && j.version == release) {
            self.since = None;
            return None;
        }
        match self.since {
            Some((was, from)) if was == green => {
                if now.saturating_duration_since(from) < SUSTAINED {
                    return None;
                }
                self.since = None;
                Some(match green {
                    true => Signal::Confirmed,
                    false => Signal::Revert,
                })
            }
            _ => {
                self.since = Some((green, now));
                None
            }
        }
    }
}

/// What the daemon says of its own release while a probation is open; the root helper acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// 60 s of green: the release stays.
    Confirmed,
    /// 60 s of red (READY-but-503): the release before comes back.
    Revert,
}

/// Longest signal the daemon writes.
const SIGNAL_MAX: u64 = 4 * 1024;

impl Signal {
    pub fn file(self) -> &'static str {
        match self {
            Signal::Confirmed => "health-confirmed.json",
            Signal::Revert => "revert-request.json",
        }
    }

    /// Leave it in `state_dir`, about `release` (the one that runs, not the one `current` names by now).
    pub fn send(self, state_dir: &Path, release: &str, at: &str) -> anyhow::Result<()> {
        let mut body = serde_json::json!({"schema": 1, "version": release, "at": at});
        if self == Signal::Revert {
            body["reason"] = "ready-but-unhealthy".into();
        }
        crate::util::fs::atomic_write(
            &state_dir.join(self.file()),
            body.to_string().as_bytes(),
            0o644,
        )
    }

    /// Whether it stands in `state_dir` and is about `release`. The file is `node111`'s: what is not
    /// one of ours says nothing.
    pub fn says(self, state_dir: &Path, release: &str) -> bool {
        read_regular(&state_dir.join(self.file()), SIGNAL_MAX)
            .ok()
            .and_then(|(b, _)| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some_and(|v| v["version"].as_str() == Some(release))
    }

    /// Whether anything stands at its place.
    pub fn stands(self, state_dir: &Path) -> bool {
        std::fs::symlink_metadata(state_dir.join(self.file())).is_ok()
    }

    /// Take it away, whatever `node111` put there. A directory, over which the daemon could not write,
    /// is moved aside first: how deep it is does not matter then.
    pub fn take(self, state_dir: &Path) {
        let path = state_dir.join(self.file());
        let gone = match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                let aside = state_dir.join(format!(".{}.gone-{}", self.file(), std::process::id()));
                std::fs::rename(&path, &aside).map(|()| discard(&aside))
            }
            _ => return,
        };
        if let Err(e) = gone.and_then(|left| left) {
            eprintln!("111 update-helper: what stood for {}: {e}", self.file());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    /// What a daemon of `release` says that looks every 5 s, `green` as given.
    fn said(
        journal: &Journal,
        release: &str,
        green: impl Fn(u32) -> bool,
        looks: u32,
    ) -> Vec<(u32, Signal)> {
        let mut watch = Watch::default();
        let began = Instant::now();
        (0..looks)
            .filter_map(|n| {
                let s = n * 5;
                let signal = watch.look(Some(journal), release, green(s), began + S * s)?;
                Some((s, signal))
            })
            .collect()
    }

    #[test]
    fn sixty_seconds_of_one_health_are_told_and_told_again() {
        use Signal::{Confirmed, Revert};
        let mut j = Journal::begin("2", "1", &Now::from(0));
        assert_eq!(
            said(&j, "2", |_| true, 26),
            [(60, Confirmed), (125, Confirmed)]
        );
        assert_eq!(said(&j, "2", |_| false, 13), [(60, Revert)]);
        // Never the same for 60 s: neither.
        assert_eq!(said(&j, "2", |s| s % 60 < 30, 200), []);
        assert_eq!(said(&j, "2", |s| s > 30, 26), [(95, Confirmed)]);
        // Of a journal about another release, or one that is closed, nothing.
        assert_eq!(said(&j, "1", |_| true, 200), []);
        j.pending = false;
        assert_eq!(said(&j, "2", |_| true, 200), []);
    }
}
