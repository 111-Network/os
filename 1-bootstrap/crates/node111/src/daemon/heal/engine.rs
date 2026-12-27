//! Layer 9 (§7.1 the trait; §7.4 the loop; §7.6 the reach class; §7.7 after the keep). Row D19: the
//! trait over the Layer 6 applier, one attempt at one action, the node-wide lock. To come: D20 (the
//! guard), D21 (`finish_keep`), D26 (the loop behind the decision route), D31 (the reach confirm),
//! D32 (restore and dismiss), D33 (Undo and the snapshots), D39 (a fix's `reverted` hook), D52 (an
//! attempt with no incident) and D53 (the `heal_remove` text and hash).
//!
//! **An action** ([`Action`]) is a change `111d` can take back. [`Action::plan`] checks it against a
//! copy of what it edits and writes nothing: every action of a proposal is planned before the first
//! one applies, each against the facts the earlier ones leave ([`Facts::follow`]). [`attempt`] then
//! runs one: snapshot, apply, probe, and keep, or the snapshot restored. The implementations are
//! [`super::actions`]'; the first are the four device actions, whose loop, words and files are Layer
//! 6's (`N/devices/applier.rs`, DECISIONS D29).
//!
//! **One apply at a time on a node** ([`NodeLock`]): Layer 6's lock, held by whoever applies from
//! before the plan to the finished decision record. There is no other one.
//!
//! **A snapshot is bytes** ([`Bytes`]), so that a restore needs nothing of the process that took it:
//! [`Action::restore`] acts through the running daemon, [`Action::restore_cold`] on files alone, at
//! the start after a run that died in between.

use crate::daemon::devices::applier::{BoxFut, DeviceLookup, Refusal};
use crate::daemon::transport::interfaces::InterfacesFile;
use crate::daemon::DaemonLayout;
use crate::install::categorize::Category;
use std::future::Future;
use std::time::Duration;

/// What an action's `snapshot()` took and its restores read: the action's own form, bounded and
/// checked again by whoever reads it back.
pub type Bytes = Vec<u8>;

/// How a restore ended: done, with a note where the target is not byte for byte its snapshot; or why
/// it was not done.
pub type Restored = Result<Option<String>, String>;

// ---------------------------------------------------------------- the plan

/// What `plan()` reads (§7.1), taken before it is called: the same facts give the same plan. A row
/// whose action reads something else adds it here.
pub struct Facts<'a> {
    /// `state/interfaces.toml` as the earlier actions of the same proposal leave it.
    pub interfaces: InterfacesFile,
    /// It belongs to a newer release: this one never writes it.
    pub interfaces_locked: bool,
    /// The node's category, which gives the posture its defaults.
    pub category: Option<Category>,
    /// The device registry: a device's serial port, and whether another task holds it.
    pub devices: &'a dyn DeviceLookup,
}

impl Facts<'_> {
    /// The facts once `diff` is made: what the next action of the proposal is planned against.
    pub fn follow(&mut self, diff: Diff) {
        match diff {
            Diff::Nothing => {}
            Diff::Interfaces { after, .. } => self.interfaces = *after,
        }
    }
}

/// What an action would change: its target before and after.
#[derive(Debug, Clone, PartialEq)]
pub enum Diff {
    /// Nothing (a refused plan).
    Nothing,
    /// `state/interfaces.toml`.
    Interfaces {
        before: Box<InterfacesFile>,
        after: Box<InterfacesFile>,
    },
}

/// An action's reach class (§7.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// It cannot cut the human off from the node.
    None,
    /// It may: it is kept only when the human confirms after it.
    MayAffect,
}

/// `plan()`'s answer (§7.1).
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub diff: Diff,
    /// The checks made before any write. A refusal writes nothing and the proposal stays open.
    pub preflight: Result<(), Refusal>,
    pub reach: Reach,
    /// It turns off something that is on. A `repair` or a `fix` asks for that by name (§7.3 rule 3);
    /// a `device` proposal keeps Layer 6's route and asks nothing more.
    pub removes_capability: bool,
    /// Stored items the change would evict.
    pub evicts: u64,
}

impl Plan {
    /// The plan of an action that is refused.
    pub fn refused(why: Refusal) -> Plan {
        Plan {
            diff: Diff::Nothing,
            preflight: Err(why),
            reach: Reach::None,
            removes_capability: false,
            evicts: 0,
        }
    }
}

// ---------------------------------------------------------------- the trait

/// Why `apply()` did not do what `plan()` said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotApplied {
    pub why: String,
    /// It had already written: the snapshot goes back.
    pub wrote: bool,
}

/// One typed action, for one attempt at it (§7.1).
pub trait Action: Send + Sync {
    /// The vocabulary name (§7.2).
    fn name(&self) -> &'static str;

    /// What the action would do. Pure: it reads `facts` and nothing else, writes nothing, and the
    /// action keeps what it resolved (a device's port), which `apply()` then does.
    fn plan(&mut self, facts: &Facts) -> Plan;

    /// The target as it is now, for the two restores: once no other route's change of it is half
    /// done, which could still be put back.
    fn snapshot(&self) -> BoxFut<'_, Bytes>;

    /// Do what `plan()` resolved; without a plan, nothing.
    fn apply(&mut self) -> BoxFut<'_, Result<(), NotApplied>>;

    /// Is the change in effect? It asserts the capability, never "is it quiet?", and answers within
    /// the probe's window; a failure `apply()` already reported fails it at once.
    fn probe(&self) -> BoxFut<'_, Result<(), String>>;

    /// Put `snapshot` back through the running daemon.
    fn restore(&self, snapshot: Bytes) -> BoxFut<'_, Restored>;

    /// Put `snapshot` back at daemon start (§7.5), before any child starts and with the store
    /// closed: files alone, each whole and synced, so that a second run after a crash in the first
    /// ends the same. There is no attempt left to ask, so the action's type answers
    /// ([`super::actions::restore_cold`]).
    fn restore_cold(layout: &DaemonLayout, snapshot: &[u8]) -> Restored
    where
        Self: Sized;
}

// ---------------------------------------------------------------- one attempt

/// How an attempt at one action ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Applied, and the probe passed.
    Kept,
    /// Refused or failed before anything was written.
    NotApplied(String),
    /// Not in effect (`why`), and the snapshot is back.
    Reverted { why: String, note: Option<String> },
    /// Not in effect (`why`), and the snapshot is not back either (`error`).
    RevertFailed { why: String, error: String },
}

/// One planned action (§7.4 steps 3 to 5, as Layer 6 runs them): snapshot, apply, probe, and keep,
/// or restore.
pub async fn attempt(action: &mut dyn Action) -> Outcome {
    let snapshot = action.snapshot().await;
    let verdict = match action.apply().await {
        Ok(()) => action.probe().await,
        Err(NotApplied { why, wrote: true }) => Err(why),
        Err(NotApplied { why, wrote: false }) => return Outcome::NotApplied(why),
    };
    let Err(why) = verdict else {
        return Outcome::Kept;
    };
    match action.restore(snapshot).await {
        Ok(note) => Outcome::Reverted { why, note },
        Err(error) => Outcome::RevertFailed { why, error },
    }
}

/// Poll `check` every `interval` until it passes or `window` closes (the last reason).
pub async fn probe_until<F, Fut>(
    window: Duration,
    interval: Duration,
    mut check: F,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let deadline = tokio::time::Instant::now() + window;
    loop {
        let last = match check().await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        if tokio::time::Instant::now() + interval > deadline {
            return Err(last);
        }
        tokio::time::sleep(interval).await;
    }
}

// ---------------------------------------------------------------- the lock

/// The node-wide lock (§7.4): one apply at a time on a node, whoever asks for it. The daemon has one
/// applier, whose lock this is ([`crate::daemon::devices::applier::Applier::node_lock`]); an apply
/// that is no `device` proposal's takes the same one.
#[derive(Debug, Default)]
pub struct NodeLock(tokio::sync::Mutex<()>);

impl NodeLock {
    /// Wait for the apply that runs, then hold the lock until the guard is dropped.
    pub async fn hold(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.0.lock().await
    }
}
