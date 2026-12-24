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
pub fn ready() {
    let _ = sd_notify(sd_notify::NotifyState::Ready);
}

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
