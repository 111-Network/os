//! `111 update-guard` — root ExecStartPre before every daemon start. If a probation
//! journal is pending and its deadline passed without confirmed health: flip
//! `current` back, clear the failed state. The node can never be permanently dead
//! on a bad release (crash-before-READY, READY-but-503, torn payload).

use crate::daemon::updater::stage::verify_tree;
use crate::daemon::DaemonLayout;
use crate::probation::Journal;
use crate::update_helper::{current_version, flip_current, flippable};
use crate::util::run::Runner;
use std::path::PathBuf;

#[derive(Debug, Default)]
pub struct GuardReport {
    /// Calver we reverted to, when a revert happened.
    pub reverted: Option<String>,
    /// Torn current payload detected (hash-check failed) with no probation open.
    pub torn_payload: bool,
}

/// Revert to a previous release: flip, clear the journal, reset-failed so the
/// service starts on the known-good release.
fn revert_to(
    layout: &DaemonLayout,
    runner: &dyn Runner,
    previous: &str,
    report: &mut GuardReport,
) -> anyhow::Result<()> {
    flip_current(layout, previous)?;
    Journal::clear(&layout.state_dir().join("update.json"))?;
    let _ = runner.run("systemctl", &["reset-failed", "111node.service"]);
    report.reverted = Some(previous.to_string());
    Ok(())
}

/// One pass. Nothing in the tree stops the daemon from starting on the release `current` names: a
/// journal that is corrupt, or not root's own (the daemon can create one while there is none), is
/// refused, logged and dropped, and a revert that cannot be made is logged.
pub fn run_with(layout: &DaemonLayout, runner: &dyn Runner, now_epoch: u64) -> GuardReport {
    let mut report = GuardReport::default();
    let path = layout.state_dir().join("update.json");
    let journal = Journal::read(&path).unwrap_or_else(|e| {
        eprintln!("111 update-guard: probation journal refused and dropped: {e:#}");
        if let Err(e) = crate::install::layout::discard(&path) {
            eprintln!("111 update-guard: {} stays: {e}", path.display());
        }
        None
    });
    let revert = |previous: &str, report: &mut GuardReport| {
        if let Err(e) = revert_to(layout, runner, previous, report) {
            eprintln!("111 update-guard: not reverted, the daemon starts on `current`: {e:#}");
        }
    };

    if let Some(j) = journal.filter(|j| j.pending && !j.health_confirmed) {
        if now_epoch > j.deadline_epoch && !j.previous.is_empty() {
            // Crash-before-READY: probation expired unconfirmed.
            revert(&j.previous, &mut report);
        }
        return report;
    }

    // No probation open (no journal, or one that ended: it stays as a tombstone): torn-payload
    // check on the current release (startup hash-check → flip to N-1, spec §Updates), to one that
    // is whole itself, so that two damaged releases are not exchanged at every start.
    if let Some(current) = current_version(layout) {
        let tree = layout.current_release();
        if tree.join("share/payload.manifest").exists() && verify_tree(&tree).is_err() {
            report.torn_payload = true;
            // newest release that is NOT the current one
            let previous = flippable(layout)
                .into_iter()
                .map(|v| v.to_string())
                .filter(|v| *v != current)
                .find(|v| verify_tree(&layout.root.join("releases").join(v)).is_ok());
            if let Some(previous) = previous {
                revert(&previous, &mut report);
            }
        }
    }
    report
}

/// Production entry (`111 update-guard`, root ExecStartPre). Always succeeds: a failed
/// `ExecStartPre=` would keep the daemon from starting.
pub fn run() -> anyhow::Result<()> {
    let layout = DaemonLayout {
        root: crate::util::paths::root(),
        etc: PathBuf::from("/etc/111"),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let report = run_with(&layout, &crate::util::run::SystemRunner, now);
    let why = if report.torn_payload {
        "the release `current` names is damaged"
    } else {
        "probation expired unconfirmed"
    };
    match &report.reverted {
        Some(to) => eprintln!("111 update-guard: {why} — reverted to {to}"),
        None if report.torn_payload => {
            eprintln!("111 update-guard: {why}, and no whole one is kept")
        }
        None => {}
    }
    Ok(())
}
