//! systemd watchdog: a dedicated task heartbeats `WATCHDOG=1` unconditionally at
//! ≤ half of WatchdogSec (30s ⇒ ≤15s), independent of health. Update windows extend
//! the watchdog via `WATCHDOG_USEC=` and restore after READY=1.
//!
//! Health gates the dashboard/API — NEVER the heartbeat (spec §Supervision:
//! the watchdog exists to kill a hung daemon, and a daemon in trouble must not
//! be able to silence its own killer).
//!
//! **The start's own deadline (Layer 8, `os/8-storage/README.md` §13.6 (1), §21 L1).** The unit is
//! `Type=notify`, so systemd kills a start that sends no `READY=1` within `TimeoutStartSec` (90 s by
//! default). What a start does to the stores (a migration's copy, the migration, the legacy import,
//! the spool's sweep) can take longer on an SD card, and a start killed there does the same work
//! again. While a [`StartWindow`] is open the heartbeat also sends `EXTEND_TIMEOUT_USEC`; it adds no
//! timer of its own, and a hung start is still killed, [`START_WINDOW_MAX`] later.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Default production interval: WatchdogSec=30 ⇒ heartbeat every 15s.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(15);
/// What one `EXTEND_TIMEOUT_USEC` asks for: systemd's own start timeout, six heartbeats, and what is
/// left for the rest of the start once a window closes.
pub const START_EXTENSION: Duration = Duration::from_secs(90);
/// The longest one window keeps the start alive: six times the 600 s a copy may take
/// (`probation::PROBATION_SECS`, Layer 8 §13.6 (5)).
pub const START_WINDOW_MAX: Duration = Duration::from_secs(3600);

/// The open [`StartWindow`]s, by when each opened.
static WINDOWS: Mutex<Vec<Instant>> = Mutex::new(Vec::new());

fn sd_notify(state: sd_notify::NotifyState<'_>) -> bool {
    sd_notify::notify(false, &[state]).is_ok()
}

fn send(msg: &str) {
    // Direct datagram for messages the sd-notify crate doesn't model
    // (WATCHDOG_USEC). Best-effort: unset NOTIFY_SOCKET ⇒ no-op.
    if let Ok(path) = std::env::var("NOTIFY_SOCKET") {
        if let Ok(sock) = std::os::unix::net::UnixDatagram::unbound() {
            let _ = sock.send_to(msg.as_bytes(), path);
        }
    }
}

/// Start work that may outlast the unit's start timeout ([`start_window`]): dropped when it is done.
#[must_use = "the start timeout is extended only while the window is held"]
#[derive(Debug)]
pub struct StartWindow {
    opened: Instant,
}

/// Open a window for a part of the daemon's start, before [`ready`] (module doc): the start timeout
/// is extended now, at every heartbeat while the window is held (at most [`START_WINDOW_MAX`]), and
/// once more when it is dropped.
pub fn start_window() -> StartWindow {
    let opened = Instant::now();
    windows().push(opened);
    extend_start();
    StartWindow { opened }
}

impl Drop for StartWindow {
    fn drop(&mut self) {
        let mut open = windows();
        if let Some(i) = open.iter().position(|o| *o == self.opened) {
            open.swap_remove(i);
        }
        drop(open);
        extend_start();
    }
}

fn windows() -> std::sync::MutexGuard<'static, Vec<Instant>> {
    WINDOWS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a window opened at `opened` still extends the start at `now`.
fn holds(opened: Instant, now: Instant) -> bool {
    now.saturating_duration_since(opened) < START_WINDOW_MAX
}

/// One `EXTEND_TIMEOUT_USEC` (systemd only ever moves the deadline later with it).
fn extend_start() {
    let usec = u32::try_from(START_EXTENSION.as_micros()).unwrap_or(u32::MAX);
    let _ = sd_notify(sd_notify::NotifyState::ExtendTimeoutUsec(usec));
}

/// Start the unconditional heartbeat task (production interval).
pub fn start_heartbeat() -> tokio::task::JoinHandle<()> {
    start_heartbeat_with(DEFAULT_INTERVAL)
}

/// Interval-injectable heartbeat. No-op (but still returns a parked task) when
/// NOTIFY_SOCKET is unset — dev runs and Termux have no systemd notify socket.
pub fn start_heartbeat_with(interval: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if std::env::var("NOTIFY_SOCKET").is_err() {
            std::future::pending::<()>().await;
            return;
        }
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let _ = sd_notify(sd_notify::NotifyState::Watchdog);
            let now = Instant::now();
            if windows().iter().any(|o| holds(*o, now)) {
                extend_start();
            }
        }
    })
}

/// Temporarily extend the watchdog deadline (update windows). The heartbeat
/// itself never pauses. `usec` is the new total budget in microseconds.
pub fn extend(usec: u64) -> anyhow::Result<()> {
    send(&format!("WATCHDOG_USEC={usec}"));
    Ok(())
}

/// Restore the default budget after the update window (READY=1 follows).
pub fn restore(default_usec: u64) -> anyhow::Result<()> {
    send(&format!("WATCHDOG_USEC={default_usec}"));
    Ok(())
}

/// READY=1 (dashboard serving; components may still be warming — /health
/// reflects those).
pub fn ready() -> Ready {
    let _ = sd_notify(sd_notify::NotifyState::Ready);
    Ready(())
}

/// That [`ready`] was told: what may only run in a daemon that serves asks for it.
#[derive(Debug)]
pub struct Ready(());

#[cfg(test)]
pub(crate) mod testing {
    use super::Duration;
    use std::os::unix::net::UnixDatagram;

    const CHILD: &str = "NODE111_TEST_NOTIFY_CHILD";

    /// What systemd reads of the test `name` of `module` (its `module_path!`), up to `READY=1`. The
    /// test runs itself as a child whose environment names the socket, so no other test's does:
    /// `None` in that child, which then sends.
    pub(crate) fn notified(module: &str, name: &str) -> Option<Vec<String>> {
        if std::env::var_os(CHILD).is_some() {
            return None;
        }
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("notify");
        let socket = UnixDatagram::bind(&path).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let module = module.split_once("::").unwrap().1;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::{name}")])
            .env(CHILD, "1")
            .env("NOTIFY_SOCKET", &path)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // read as they come: a full socket would hold the child
        let mut sent: Vec<String> = Vec::new();
        let mut buf = [0u8; 256];
        while sent.last().is_none_or(|m| m != "READY=1") {
            let Ok(n) = socket.recv(&mut buf) else {
                let _ = child.kill();
                panic!("{name}: no READY=1 after {sent:?}, {:?}", child.wait());
            };
            sent.push(String::from_utf8_lossy(&buf[..n]).trim().to_string());
        }
        assert!(child.wait().unwrap().success());
        Some(sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Layer 8 §13.6 (1): what systemd reads of a start with a window in it.
    #[test]
    fn a_window_extends_the_start_until_it_closes_and_ready_comes_after() {
        let name = "a_window_extends_the_start_until_it_closes_and_ready_comes_after";
        let Some(sent) = testing::notified(module_path!(), name) else {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            return rt.block_on(async {
                let _beat = start_heartbeat_with(Duration::from_millis(20));
                tokio::time::sleep(Duration::from_millis(100)).await;
                let window = start_window();
                // the start's own thread, blocked as a copy blocks it
                std::thread::sleep(Duration::from_millis(300));
                drop(window);
                tokio::time::sleep(Duration::from_millis(100)).await;
                ready();
            });
        };
        let extend = "EXTEND_TIMEOUT_USEC=90000000";
        let first = sent.iter().position(|m| m == extend).expect("extended");
        let last = sent.iter().rposition(|m| m == extend).unwrap();
        assert!(first > 1, "nothing is extended before the window: {sent:?}");
        let within = &sent[first..=last];
        let extended = within.iter().filter(|m| *m == extend).count();
        assert!(
            extended >= 5,
            "at once, on the heartbeats, at the end: {sent:?}"
        );
        assert!(within.iter().any(|m| m == "WATCHDOG=1"), "{sent:?}");
        assert!(
            sent[last + 1..].iter().any(|m| m == "WATCHDOG=1"),
            "the heartbeat goes on, without the extension: {sent:?}"
        );
    }

    /// A hung start is not kept alive for ever.
    #[test]
    fn a_window_holds_the_start_for_a_bounded_time() {
        let opened = Instant::now();
        assert!(holds(opened, opened));
        let last = opened + START_WINDOW_MAX - Duration::from_secs(1);
        assert!(holds(opened, last));
        assert!(!holds(opened, opened + START_WINDOW_MAX));
        assert!(START_EXTENSION >= 4 * DEFAULT_INTERVAL);
        assert!(START_WINDOW_MAX.as_secs() >= 6 * crate::probation::PROBATION_SECS);
    }
}

#[cfg(test)]
mod beat_tests {
    use super::*;
    use std::os::unix::net::UnixDatagram;
    use std::process::{Child, Command, Stdio};
    use std::time::Instant;

    /// Set on the process below.
    const CHILD: &str = "NODE111_TEST_WATCHDOG_CHILD";

    /// Not a test by itself: the daemon's calls, in a process of its own (`NOTIFY_SOCKET` is
    /// process-wide, and this binary's other tests must not see it).
    #[tokio::test]
    async fn child() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        let beats = start_heartbeat();
        ready();
        extend(600_000_000).unwrap();
        restore(30_000_000).unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(120), beats).await;
    }

    /// Killed on drop.
    struct Running(Child);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The next datagram, which must come before `deadline` (a socket timeout may overrun it a little).
    fn next(sock: &UnixDatagram, deadline: Instant) -> String {
        let left = deadline.saturating_duration_since(Instant::now());
        sock.set_read_timeout(Some(left.max(Duration::from_millis(1))))
            .unwrap();
        let mut buf = [0u8; 256];
        let n = sock.recv(&mut buf).expect("no datagram in time");
        assert!(Instant::now() < deadline, "the datagram came too late");
        String::from_utf8(buf[..n].to_vec()).unwrap()
    }

    /// `WatchdogSec=` of the unit the installer writes.
    fn watchdog_sec() -> Duration {
        let unit = concat!(env!("CARGO_MANIFEST_DIR"), "/../../systemd/111node.service");
        let unit = std::fs::read_to_string(unit).unwrap();
        let secs = unit
            .lines()
            .find_map(|l| l.strip_prefix("WatchdogSec="))
            .expect("the unit has a watchdog");
        Duration::from_secs(secs.parse().expect("plain seconds"))
    }

    /// §Supervision: `WATCHDOG=1` reaches the notify socket within one production interval of the start
    /// and again one interval later, half of the unit's `WatchdogSec=` each, whatever an update window
    /// sends beside it.
    #[test]
    fn the_heartbeat_arrives_twice_in_every_watchdog_period() {
        let period = watchdog_sec();
        assert!(DEFAULT_INTERVAL * 2 <= period, "{period:?}");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notify");
        let sock = UnixDatagram::bind(&path).unwrap();
        let start = Instant::now();
        let _child = Running(
            Command::new(std::env::current_exe().unwrap())
                .args(["daemon::watchdog::beat_tests::child", "--exact"])
                .env(CHILD, "1")
                .env("NOTIFY_SOCKET", &path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );

        // the start: the first beat and the three calls, in no fixed order between the two; counted from before
        // the spawn, so a heartbeat that begins one interval late is late here
        let mut seen: Vec<String> = (0..4)
            .map(|_| next(&sock, start + DEFAULT_INTERVAL))
            .collect();
        let first = Instant::now();
        let beat = seen
            .iter()
            .position(|m| m.trim_end() == "WATCHDOG=1")
            .expect("a first beat");
        seen.remove(beat);
        assert_eq!(
            seen.iter().map(|m| m.trim_end()).collect::<Vec<_>>(),
            [
                "READY=1",
                "WATCHDOG_USEC=600000000",
                "WATCHDOG_USEC=30000000"
            ]
        );

        // half a period is the contract, a quarter more the slack of a loaded box; systemd acts after a whole one
        assert_eq!(next(&sock, first + period).trim_end(), "WATCHDOG=1");
        assert!(
            first.elapsed() < DEFAULT_INTERVAL + period / 4,
            "the second beat came after {:?}",
            first.elapsed()
        );
    }
}
