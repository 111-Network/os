//! Layer 8 (`os/8-storage/README.md` §4.2 items 1 to 5, §4.3 steps 2 to 4, §4.5's offer flags and
//! `full`, §4.6; §15.1 "Inert by default"; §22 C7, C14, D5, D17; row D10): the one node budget, on
//! the housekeeping pass.
//!
//! **`keep`** (§4.2 item 1). [`default_keep`] is computed at the first start of a Layer 8 release
//! from one `statvfs` of the root and stored as `keep_default`, once; `keep_bytes`, a human's
//! figure, replaces it. A figure is stored only when it is worth keeping for good: with `statvfs`
//! failing there is none yet, and one taken below the disk's floor (for a hub that is 0 bytes) is
//! only held in memory; the first pass that can then stores it. While `state/storage.json` cannot
//! be read the budget has no figure and does nothing: the file may hold a larger one a human set.
//!
//! **The caps** ([`Caps`], §4.2 item 3): the `logs` reserve, then `fabric` 3/4 and the node-state
//! store 1/4, inside it `heal` a quarter and `agent` the rest. The reserve counts the child logs on
//! disk, an earlier run's too ([`logs_there`]), so a start over the same files writes no other
//! watermark. `caps.agent` and `caps.heal` each replace that class's share and no other's. Until a
//! human sets `keep_bytes` the fabric's cap is never below the built 512 MiB.
//!
//! **The pass** ([`Budget::on_pass`]). Step 2 takes the pass's figures, the totals in memory and one
//! `stat` per capped log. Step 3 sets the fabric's watermark when its cap changed, one settings write
//! per change; the first also pins `quota.transit` at what it was (§4.2 item 4). It waits while the
//! fabric is down. Step 4, with the classes together over `keep` or the disk below its floor:
//! `agent` and `heal`, the one furthest over its cap first, each down to its low mark (90 % of its
//! cap), until neither holds. The caps order the reclaim and never trigger it. A pass removes at
//! most [`RECLAIM_PER_PASS`]; what is left goes on the next ones.
//!
//! **`full`** (§4.5). A class that must reclaim before its export offer was answered removes nothing
//! and is `full` until the offer is answered and a reclaim removed something, or until the budget
//! has room again. The answer is a flag in the store's `meta` ([`Budget::answer_offer`]), read once,
//! by the first pass that needs it.
//!
//! **Totals not read yet.** After a start `ns_totals` are unknown until the store's first use
//! (§2.2 rule 7). `state.db`'s size, one `stat`, stands for them, and only when that puts the pass
//! in step 4 is the store opened for them.
//!
//! **The fit** ([`Budget::fit`], [`fit_in`], §4.6): the one check before a dataset or a component's
//! file is written. A figure that cannot be read never fits.
//!
//! **Never adds** (§1 rule 2): a walk, a timer, a task, a clock in a decision, a store open unless
//! step 4 reclaims, a write without a change.

use crate::daemon::components::{manifest, registry};
use crate::daemon::fabric::{self, settings::is_hub_category, FabricHandle};
use crate::daemon::housekeeping::{PassCtx, PRUNE_EVERY};
use crate::daemon::intelligence::paths;
use crate::daemon::meshtastic::meshmud;
use crate::daemon::services::probe;
use crate::daemon::state::service::{Class, ServiceError, StateService};
use crate::daemon::state::{Durability, NodeState, NsTotal, StateError};
use crate::daemon::storage::settings::{self, StorageSettings, UpdateError};
use crate::daemon::storage::{logs, reclaim};
use crate::daemon::{origin, DaemonLayout};
use mesh111::store::prune::DEFAULT_HIGH_WATERMARK;
use mesh111::store::{self, DiskSpace, Store, Watermarks};
use rusqlite::{params, OptionalExtension};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// The most `keep_default` is on a node that is no hub (§4.2 item 1): 2 GiB.
pub const DEFAULT_KEEP_MAX: u64 = 2 << 30;
/// A class's low mark, in per cent of its cap (§4.3 step 4).
pub const LOW_MARK: u64 = 90;
/// The most one pass removes of the records (default; measured at build), a task's working tree not
/// counted. A `keep` lowered by a lot is reclaimed over several passes, so the pass's later steps and
/// the daemon's stop, which waits for the pass, never wait for all of it.
pub const RECLAIM_PER_PASS: u64 = 64 << 20;
/// Passes before a reclaim that removed nothing is tried again while the class holds the same rows
/// and bytes, so the store closes meanwhile.
const RETRY_PASSES: u64 = 32;
/// The `meta` keys of the answered export offers (§4.5), in the order of [`Class::ALL`].
const OFFER_KEYS: [&str; 2] = ["export_offered.agent", "export_offered.heal"];

// ---------------------------------------------------------------- the arithmetic (§4.2, §4.6)

/// `per_cent` (at most 100) of `n`, rounded down.
fn percent(n: u64, per_cent: u64) -> u64 {
    u64::try_from(u128::from(n) * u128::from(per_cent) / 100).unwrap_or(u64::MAX)
}

/// The default `keep` (§4.2 item 1) on a disk with these figures: on Termux min(2 GiB, 10 % of the
/// free space); on a hub (the role, or category 4A or 4B) min(25 % of the volume, the free space
/// above the floor); on every other node min(2 GiB, 15 % of the free space).
pub fn default_keep(termux: bool, hub: bool, disk: DiskSpace) -> u64 {
    let figure = if termux {
        percent(disk.free, 10).min(DEFAULT_KEEP_MAX)
    } else if hub {
        (disk.total / 4).min(disk.free.saturating_sub(disk.floor()))
    } else {
        percent(disk.free, 15).min(DEFAULT_KEEP_MAX)
    };
    figure.min(settings::MAX_BYTES)
}

/// The rule that gave `keep` (§16.2 `keep.rule`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// The default of a Termux node.
    Termux,
    /// The default of a hub.
    Hub,
    /// The default of every other node.
    Linux,
    /// `keep_bytes`, a human's figure.
    User,
}

/// The cap in force of each budgeted class (§4.2 item 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// The `logs` reserve.
    pub logs: u64,
    /// The fabric's high watermark.
    pub fabric: u64,
    /// `caps.agent`, or the share.
    pub agent: u64,
    /// `caps.heal`, or the share.
    pub heal: u64,
}

impl Caps {
    /// The caps under `keep` with this `logs` reserve ([`logs::Figure::reserve`]).
    pub fn of(keep: u64, logs: u64, s: &StorageSettings) -> Caps {
        let rest = keep.saturating_sub(logs);
        let node = rest / 4;
        let heal = node / 4;
        let mut fabric = rest - node;
        if s.keep_bytes().is_none() {
            fabric = fabric.max(DEFAULT_HIGH_WATERMARK);
        }
        Caps {
            logs,
            fabric,
            agent: s.cap(Class::Agent).unwrap_or(node - heal),
            heal: s.cap(Class::Heal).unwrap_or(heal),
        }
    }

    /// A node-state class's cap.
    pub fn class(&self, class: Class) -> u64 {
        match class {
            Class::Agent => self.agent,
            Class::Heal => self.heal,
        }
    }

    /// `keep.effective` (§16.2): the sum of the caps in force.
    pub fn effective(&self) -> u64 {
        [self.fabric, self.agent, self.heal]
            .iter()
            .fold(self.logs, |sum, cap| sum.saturating_add(*cap))
    }
}

/// What the budgeted classes hold (§4.3 step 2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Held {
    /// 0 until a pass found the fabric live.
    fabric: u64,
    logs: u64,
    agent: NsTotal,
    heal: NsTotal,
    /// `state.db`'s size while the totals of `agent` and `heal` are unknown.
    unread: u64,
}

impl Held {
    fn class(&self, class: Class) -> NsTotal {
        match class {
            Class::Agent => self.agent,
            Class::Heal => self.heal,
        }
    }

    fn total(&self) -> u64 {
        [self.logs, self.agent.bytes, self.heal.bytes, self.unread]
            .iter()
            .fold(self.fabric, |sum, n| sum.saturating_add(*n))
    }
}

/// What a file is written for (§4.6): which filesystem takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Takes {
    /// `state/origin/`: a fetch, a draft, an import. It may be its own filesystem (§5.1).
    Origin,
    /// `cache/packages/`: a component's file, always on the root's filesystem.
    ComponentCache,
}

/// A fit that passed (§7.7's `facts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fit {
    /// Free space now.
    pub free: u64,
    /// Free space after, less the room the budget has not used.
    pub free_after: u64,
}

/// A fit that did not pass (`409 insufficient_space`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoFit {
    /// The bytes that would have to be free, and those that are.
    Space {
        /// The file, its sidecar, the budget's unused room and the floor.
        needed: u64,
        /// Free space now.
        free: u64,
    },
    /// A figure the check needs cannot be read now: which one.
    Unknown(&'static str),
}

impl std::fmt::Display for NoFit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoFit::Space { needed, free } => {
                write!(
                    f,
                    "not enough free space: {needed} bytes needed, {free} free"
                )
            }
            NoFit::Unknown(what) => write!(f, "cannot tell whether it fits: {what}"),
        }
    }
}

impl std::error::Error for NoFit {}

/// §4.6's condition on one filesystem: `free − size − sidecar ≥ floor + unused`.
pub fn fits(disk: DiskSpace, unused: u64, size: u64, sidecar: u64) -> Result<Fit, NoFit> {
    if disk.total == 0 {
        return Err(NoFit::Unknown(NO_DISK));
    }
    let taken = size
        .checked_add(sidecar)
        .and_then(|n| n.checked_add(unused));
    let needed = taken.and_then(|n| n.checked_add(disk.floor()));
    match (taken, needed) {
        (Some(taken), Some(needed)) if needed <= disk.free => Ok(Fit {
            free: disk.free,
            free_after: disk.free - taken,
        }),
        _ => Err(NoFit::Space {
            needed: needed.unwrap_or(u64::MAX),
            free: disk.free,
        }),
    }
}

const NO_DISK: &str = "the disk's free space cannot be read";
const NO_KEEP: &str = "the storage settings cannot be read";

type DiskFn = fn(&Path) -> Option<DiskSpace>;

/// `statvfs`, a filesystem that reports no size read as unknown.
fn disk_of(path: &Path) -> Option<DiskSpace> {
    fabric::disk_space(path).filter(|d| d.total > 0)
}

/// [`Budget::fit`] for a caller outside the daemon (the dataset verbs, §7.6), with `keep` and the
/// bytes the budgeted classes hold as it knows them.
pub fn fit_in(
    root: &Path,
    takes: Takes,
    (keep, held): (u64, u64),
    size: u64,
    sidecar: u64,
) -> Result<Fit, NoFit> {
    let unused = || Ok(keep.saturating_sub(held));
    fit_with(disk_of, root, takes, unused, size, sidecar)
}

fn fit_with(
    disk: DiskFn,
    root: &Path,
    takes: Takes,
    unused: impl FnOnce() -> Result<u64, NoFit>,
    size: u64,
    sidecar: u64,
) -> Result<Fit, NoFit> {
    let own = match takes {
        Takes::ComponentCache => None,
        Takes::Origin => origin_disk_with(disk, root)?,
    };
    match own {
        Some(d) => fits(d, 0, size, sidecar),
        None => {
            let d = disk(root).ok_or(NoFit::Unknown(NO_DISK))?;
            fits(d, unused()?, size, sidecar)
        }
    }
}

/// The figures of `state/origin/` when it is another filesystem than the root's (§5.1; §16.2
/// `disk.origin`); `None` when it is the root's, or not there yet.
pub fn origin_disk(root: &Path) -> Result<Option<DiskSpace>, NoFit> {
    origin_disk_with(disk_of, root)
}

fn origin_disk_with(disk: DiskFn, root: &Path) -> Result<Option<DiskSpace>, NoFit> {
    let dir = origin::dir(&root.join("state"));
    let here = match std::fs::metadata(&dir) {
        Ok(m) => m.dev(),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(NoFit::Unknown("state/origin/ cannot be read")),
    };
    let roots = std::fs::metadata(root)
        .map_err(|_| NoFit::Unknown(NO_DISK))?
        .dev();
    if here == roots {
        return Ok(None);
    }
    disk(&dir).map(Some).ok_or(NoFit::Unknown(NO_DISK))
}

// ---------------------------------------------------------------- the figures (§16.2)

/// `keep` (§16.2 `StorageKeep`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keep {
    /// The budget in force.
    pub bytes: u64,
    /// `keep_default`.
    pub default: u64,
    /// The sum of the caps in force.
    pub effective: u64,
    /// What gave `bytes`.
    pub rule: Rule,
}

/// One budgeted class (§16.2 `StorageClass`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassFigure {
    /// §4.1's id.
    pub id: &'static str,
    /// What it holds.
    pub bytes: u64,
    /// Its cap; `None` while `keep` is unknown.
    pub cap: Option<u64>,
    /// §4.5: it stopped growing. False for `fabric` and `logs`.
    pub full: bool,
    /// The last pass had to reclaim it and its export offer is unanswered. False for `fabric`, whose
    /// flag the store's own pass reports (`PruneReport::export_offer_needed`), and for `logs`.
    pub export_offer_needed: bool,
}

/// What `GET /api/v1/storage` and the `storage` frame show of the budget (§16.2, §16.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Figures {
    /// The last pass's `statvfs` figure.
    pub disk: Option<DiskSpace>,
    /// Free space was below the floor on the last pass (§4.2 item 5).
    pub disk_low: bool,
    /// `None` while the settings cannot be read.
    pub keep: Option<Keep>,
    /// `fabric`, `agent`, `heal`, `logs`.
    pub classes: [ClassFigure; 4],
    /// Reclaims since the start that removed something: another value is a reclaim since.
    pub reclaims: u64,
}

// ---------------------------------------------------------------- the budget

/// What the budget holds in memory between passes.
#[derive(Default)]
struct Inner {
    /// The settings as last read or written; `None` until the file was read.
    settings: Option<StorageSettings>,
    /// The default this run computed, in force while the file holds none.
    default: Option<u64>,
    /// `default` is this node's figure for good: the file holds it, or refused it for this run.
    settled: bool,
    disk: Option<DiskSpace>,
    /// The fabric's live bytes on the last pass that knew them.
    fabric: Option<u64>,
    /// The high watermark the store is known to hold.
    watermark: Option<u64>,
    /// Whether each class's offer was answered, once read.
    offered: [Option<bool>; 2],
    offer_needed: [bool; 2],
    /// The totals and the pass tick of a reclaim that removed nothing.
    barren: [Option<(NsTotal, u64)>; 2],
    reclaims: u64,
    /// The failure last said, by what failed.
    said: BTreeMap<&'static str, String>,
}

/// The node's budget: one per daemon ([`start`]).
pub struct Budget {
    root: PathBuf,
    termux: bool,
    /// Category 4A or 4B.
    hub_category: bool,
    service: StateService,
    fabric: Weak<FabricHandle>,
    disk: DiskFn,
    logs: fn(&Path) -> logs::Figure,
    /// [`logs::opened`].
    opened: fn(&Path),
    /// [`crate::config::TERMUX_LOG`] on a Termux node: the daemon's own log, outside the root.
    own_log: Option<PathBuf>,
    /// [`RECLAIM_PER_PASS`].
    per_pass: u64,
    /// Held over each read and write of the settings file until `inner` holds what it said, so the
    /// two never differ; taken before `inner`, never while it is held.
    file: Mutex<()>,
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Budget")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// The daemon's budget, which the pass runs.
static CURRENT: Mutex<Option<Arc<Budget>>> = Mutex::new(None);

/// The daemon's budget; `None` before [`start`].
pub fn current() -> Option<Arc<Budget>> {
    lock(&CURRENT).clone()
}

/// The budget's start, once, after the store's and the fabric's and before the first pass: the
/// settings read, `keep_default` written if this is the node's first start with a budget (§4.2 item
/// 1; that start's one write), and the budget made [`current`].
pub fn start(
    layout: &DaemonLayout,
    store: &Arc<NodeState>,
    category: Option<&str>,
    fabric: &Arc<FabricHandle>,
) -> Arc<Budget> {
    let budget = Arc::new(Budget::new(layout, store, category, fabric));
    budget.begin(layout);
    if let Some(s) = &lock(&budget.inner).settings {
        logs::set_max_file_bytes(s.log_max_file_bytes());
    }
    *lock(&CURRENT) = Some(Arc::clone(&budget));
    budget
}

/// §4.3 steps 2 to 4 of the daemon's budget; nothing before [`start`].
pub fn on_pass(ctx: &PassCtx) {
    if let Some(budget) = current() {
        budget.on_pass(ctx);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The logs of the daemon's children that are on disk, by name: `supervise::open_log` tells the rings
/// of a log only once its child starts, some of them minutes into a run or never, and the reserve
/// counts the capped files that exist (§4.2 item 3, §13.8). A child added to the daemon is added
/// here; a component's is found by its declaration. Nothing is listed: a component's directory may
/// hold its program's own logs.
fn logs_there(layout: &DaemonLayout) -> Vec<PathBuf> {
    let mut there = vec![
        paths::agent_log(layout),
        paths::model_log(layout),
        probe::rnsd_log(layout),
        probe::meshmud_log(layout),
        meshmud::state_dir(&layout.root).join("presence.log"),
    ];
    there.extend(manifest::load_embedded().iter().map(|c| {
        let dir = registry::Paths::of(&layout.root, c).bridge;
        dir.join(format!("{}.log", c.id))
    }));
    there.retain(|log| is_log(log));
    there
}

/// A regular file: a link is neither rotated nor counted (§13.8).
fn is_log(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// `class`'s place in [`Class::ALL`].
fn at(class: Class) -> usize {
    match class {
        Class::Agent => 0,
        Class::Heal => 1,
    }
}

impl Inner {
    /// Whether `keep_default` is this node's for good (`settled`, or the file holds it).
    fn has_default(&self) -> bool {
        let stored = self.settings.as_ref().map(StorageSettings::keep_default);
        self.settled || stored.flatten().is_some()
    }

    /// `keep`, and the caps with `logs` as their reserve's figure; `None` while it is unknown.
    fn caps(&self, logs: &logs::Figure) -> Option<(u64, Caps)> {
        let s = self.settings.as_ref()?;
        let keep = s.keep_bytes().or(s.keep_default()).or(self.default)?;
        let reserve = logs.reserve(s.log_max_file_bytes());
        Some((keep, Caps::of(keep, reserve, s)))
    }

    /// Says a failure of `what` once, until it changes or `what` works again.
    fn say(&mut self, what: &'static str, failure: Option<String>) {
        match failure {
            None => {
                self.said.remove(what);
            }
            Some(why) if self.said.get(what) != Some(&why) => {
                eprintln!("111 storage: {what}: {why}");
                self.said.insert(what, why);
            }
            Some(_) => {}
        }
    }
}

impl Budget {
    fn new(
        layout: &DaemonLayout,
        store: &Arc<NodeState>,
        category: Option<&str>,
        fabric: &Arc<FabricHandle>,
    ) -> Budget {
        Budget {
            root: layout.root.clone(),
            termux: crate::config::on_termux(),
            hub_category: is_hub_category(category),
            service: StateService::of(Arc::clone(store)),
            fabric: Arc::downgrade(fabric),
            disk: disk_of,
            logs: logs::figure,
            opened: logs::opened,
            own_log: crate::config::on_termux().then(|| crate::config::TERMUX_LOG.into()),
            per_pass: RECLAIM_PER_PASS,
            file: Mutex::default(),
            inner: Mutex::default(),
        }
    }

    /// What a start does before the first pass: the logs on disk told to the rings, the settings
    /// read, `keep_default` stored once.
    fn begin(&self, layout: &DaemonLayout) {
        let own = self.own_log.iter().filter(|log| is_log(log)).cloned();
        for log in logs_there(layout).into_iter().chain(own) {
            (self.opened)(&log);
        }
        self.refresh(None);
    }

    fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    /// The hub role as it is now, or a hub's category.
    fn hub(&self) -> bool {
        self.hub_category
            || self
                .fabric
                .upgrade()
                .is_some_and(|f| f.persisted().fabric.hub_role)
    }

    /// The settings, read until the file was read once, and `keep_default`, stored once (module
    /// doc). In the steady state nothing is read. A default held in memory only is taken again when
    /// `disk`, the pass's figure, is above its floor: a disk that stays full costs no `statvfs`.
    fn refresh(&self, disk: Option<DiskSpace>) {
        let clear = disk.is_some_and(|d| !d.below_floor());
        let owed = {
            let i = lock(&self.inner);
            i.settings.is_none() || !i.has_default() && (i.default.is_none() || clear)
        };
        if owed {
            blocking(|| self.settle_default());
        }
    }

    fn settle_default(&self) {
        const WHAT: &str = "the budget waits";
        let _file = lock(&self.file);
        let dir = self.state_dir();
        let unread = lock(&self.inner).settings.is_none();
        if unread {
            let read = settings::load(&dir);
            let mut i = lock(&self.inner);
            match read {
                // an invalid file that could not be moved aside is still the one a human repairs
                Ok(l) if l.invalid.as_ref().is_some_and(|x| x.moved_to.is_none()) => return,
                Ok(l) => {
                    i.settings = Some(l.settings);
                    i.say(WHAT, None);
                }
                Err(e) => return i.say(WHAT, Some(e.to_string())),
            }
        }
        if lock(&self.inner).has_default() {
            return;
        }
        // the root's own: the pass's may be of `fabric/`
        let Some(disk) = (self.disk)(&self.root) else {
            return;
        };
        let figure = default_keep(self.termux, self.hub(), disk);
        {
            let mut i = lock(&self.inner);
            if disk.below_floor() {
                i.default.get_or_insert(figure);
                return;
            }
            i.default = Some(figure);
            // whatever the write's end: a file that refuses it is not written to on every pass
            i.settled = true;
        }
        let stored = settings::update(&dir, |s| s.init_keep_default(figure));
        let mut i = lock(&self.inner);
        match stored {
            Ok((s, _)) => i.settings = Some(s),
            Err(e) => i.say("keep_default is not stored", Some(e.to_string())),
        }
    }

    /// The one way to change a budget key of `state/storage.json` while the daemon runs (row D14's
    /// `PATCH`; [`settings::update`]): the budget and the log rings follow it, the watermark on the
    /// next pass. Blocks on the file: a route calls it off the async runtime.
    pub fn update<E>(
        &self,
        change: impl FnOnce(&mut StorageSettings) -> Result<(), E>,
    ) -> Result<(StorageSettings, bool), UpdateError<E>> {
        let _file = lock(&self.file);
        let (s, wrote) = settings::update(&self.state_dir(), change)?;
        // without a write the file may be one that cannot be read at all: what is in force stays
        if wrote {
            let mut i = lock(&self.inner);
            let max = s.log_max_file_bytes();
            if i.settings.as_ref().map(StorageSettings::log_max_file_bytes) != Some(max) {
                logs::set_max_file_bytes(max);
            }
            // a file moved aside meanwhile lost `keep_default`
            i.settled &= s.keep_default().is_some();
            i.settings = Some(s.clone());
            i.barren = [None; 2];
        }
        Ok((s, wrote))
    }

    /// The one way to read the settings in force while the daemon runs (row D14); `None` while the
    /// file cannot be read. From memory: it waits neither for the file nor for a write of it.
    pub fn settings(&self) -> Option<StorageSettings> {
        lock(&self.inner).settings.clone()
    }

    /// §4.3 steps 2 to 4. Called by one task only, the housekeeping's; `inner` is never held over
    /// the settings file's, the fabric's or the store's work, so a route that reads the figures never
    /// waits for it.
    pub fn on_pass(&self, ctx: &PassCtx) {
        self.refresh(ctx.disk);
        let logs = (self.logs)(&self.root);
        let (fabric, caps) = {
            let mut i = lock(&self.inner);
            i.disk = ctx.disk;
            i.fabric = ctx.fabric_live_bytes.or(i.fabric);
            (i.fabric, i.caps(&logs))
        };
        let Some((keep, caps)) = caps else { return };
        if ctx.fabric_live_bytes.is_some() {
            self.set_watermark(caps.fabric);
        }
        self.reclaim(ctx, keep, &caps, || self.held(fabric, &logs));
    }

    /// Step 2's figures: no walk, no store open.
    fn held(&self, fabric: Option<u64>, logs: &logs::Figure) -> Held {
        let store = self.service.store();
        let mut held = Held {
            fabric: fabric.unwrap_or(0),
            logs: logs.bytes,
            ..Held::default()
        };
        if store.totals().is_some() {
            // known, so read from memory
            held.agent = self.service.usage_of(Class::Agent).unwrap_or_default();
            held.heal = self.service.usage_of(Class::Heal).unwrap_or_default();
        } else {
            held.unread = store.file_bytes().unwrap_or(0);
        }
        held
    }

    /// Step 3: `high` as the fabric's high watermark, written only when the store holds another.
    fn set_watermark(&self, high: u64) {
        const WHAT: &str = "the fabric's share is not set";
        if lock(&self.inner).watermark == Some(high) {
            return;
        }
        let Some(handle) = self.fabric.upgrade() else {
            return;
        };
        let Some(done) = handle
            .fabric()
            .and_then(|f| wait(f.with_store(move |s| apply_watermark(s, high))))
        else {
            return;
        };
        let mut i = lock(&self.inner);
        match done {
            Ok(Ok(())) => {
                i.watermark = Some(high);
                i.say(WHAT, None);
            }
            Ok(Err(e)) => i.say(WHAT, Some(e.to_string())),
            Err(e) => i.say(WHAT, Some(e.to_string())),
        }
    }

    /// Step 4 (module doc).
    fn reclaim(&self, ctx: &PassCtx, keep: u64, caps: &Caps, read: impl Fn() -> Held) {
        const WHAT: &str = "the node-state store cannot be reclaimed";
        let store = self.service.store();
        let mut disk = ctx.disk.unwrap_or(DiskSpace::UNKNOWN);
        let over = |total: u64, disk: &DiskSpace| total > keep || disk.below_floor();
        let mut held = read();
        if store.totals().is_none() && over(held.total(), &disk) {
            // unavailable: nothing is written to it either, and its next use tries it again
            if store.unavailable().is_some() || self.service.usage().is_err() {
                return;
            }
            held = read();
        }
        let mut total = held.total();
        let mut classes = Class::ALL.map(|c| (c, held.class(c), caps.class(c)));
        classes.sort_by_key(|(_, used, cap)| Reverse(i128::from(used.bytes) - i128::from(*cap)));
        let mut left = self.per_pass;
        for (class, used, cap) in classes {
            let mark = percent(cap, LOW_MARK);
            if !over(total, &disk) || used.bytes <= mark {
                self.settle(class, false, false);
                continue;
            }
            match self.offered(class) {
                Ok(true) => {}
                Ok(false) => {
                    self.settle(class, true, true);
                    continue;
                }
                Err(e) => return lock(&self.inner).say(WHAT, Some(e.to_string())),
            }
            if left == 0 || self.is_barren(class, used, ctx.tick) {
                continue;
            }
            let want = (used.bytes - mark).min(left);
            // with the trees of the tasks it deletes (row D11), as long as they are large
            match blocking(|| reclaim::reclaim(&self.service, class, want)) {
                Ok(r) => {
                    total = total.saturating_sub(r.bytes);
                    left = left.saturating_sub(r.bytes);
                    disk.free = disk.free.saturating_add(r.file_bytes);
                    self.settle(class, r.rows == 0 && self.service.is_full(class), false);
                    let mut i = lock(&self.inner);
                    i.barren[at(class)] = (r.rows == 0).then_some((used, ctx.tick));
                    i.reclaims += u64::from(r.rows > 0);
                    i.say(WHAT, None);
                }
                Err(e) => lock(&self.inner).say(WHAT, Some(e.to_string())),
            }
        }
    }

    fn settle(&self, class: Class, full: bool, offer_needed: bool) {
        self.service.set_full(class, full);
        lock(&self.inner).offer_needed[at(class)] = offer_needed;
    }

    /// The last reclaim of `class` removed nothing, and it holds the same rows since.
    fn is_barren(&self, class: Class, used: NsTotal, tick: u64) -> bool {
        lock(&self.inner).barren[at(class)].is_some_and(|(then, at)| {
            then == used && tick.wrapping_sub(at) / PRUNE_EVERY < RETRY_PASSES
        })
    }

    /// Whether `class`'s export offer was answered (§4.5), read from the store once.
    pub fn offered(&self, class: Class) -> Result<bool, ServiceError> {
        if let Some(known) = lock(&self.inner).offered[at(class)] {
            return Ok(known);
        }
        let read = self.service.store().read(|c| -> Result<_, StateError> {
            Ok(
                c.prepare_cached("SELECT value = 1 FROM meta WHERE key = ?1")?
                    .query_row(params![OFFER_KEYS[at(class)]], |r| r.get(0))
                    .optional()?,
            )
        })?;
        // an answer given while this read ran stands
        Ok(*lock(&self.inner).offered[at(class)].get_or_insert(read.unwrap_or(false)))
    }

    /// A human answered `class`'s export offer (§4.5; `POST /api/v1/storage/export-offer`): the next
    /// pass that must reclaims it.
    pub fn answer_offer(&self, class: Class) -> Result<(), ServiceError> {
        const SET: &str = "INSERT INTO meta (key, value) VALUES (?1, 1)
             ON CONFLICT (key) DO UPDATE SET value = 1";
        self.service
            .store()
            .write(Durability::Normal, |w| -> Result<_, StateError> {
                Ok(w.tx().execute(SET, params![OFFER_KEYS[at(class)]])?)
            })?;
        let mut i = lock(&self.inner);
        i.offered[at(class)] = Some(true);
        i.offer_needed[at(class)] = false;
        Ok(())
    }

    /// §4.6 for `size` bytes and their `sidecar`, on free space read now.
    pub fn fit(&self, takes: Takes, size: u64, sidecar: u64) -> Result<Fit, NoFit> {
        let unused = || {
            let logs = (self.logs)(&self.root);
            let (fabric, caps) = {
                let i = lock(&self.inner);
                (i.fabric, i.caps(&logs))
            };
            let (keep, _) = caps.ok_or(NoFit::Unknown(NO_KEEP))?;
            Ok(keep.saturating_sub(self.held(fabric, &logs).total()))
        };
        fit_with(self.disk, &self.root, takes, unused, size, sidecar)
    }

    /// The budget's figures as they are now, the disk's and the fabric's as the last pass took them.
    /// Opens nothing: `agent` and `heal` read 0 until the totals are known, so a route calls
    /// [`StateService::usage`] first (§2.2 rule 7).
    pub fn figures(&self) -> Figures {
        let hub = self.hub();
        let logs = (self.logs)(&self.root);
        let i = lock(&self.inner);
        let held = self.held(i.fabric, &logs);
        let caps = i.caps(&logs);
        let node = |class: Class| ClassFigure {
            id: class.id(),
            bytes: held.class(class).bytes,
            cap: caps.map(|(_, c)| c.class(class)),
            full: self.service.is_full(class),
            export_offer_needed: i.offer_needed[at(class)],
        };
        let other = |id, bytes, cap| ClassFigure {
            id,
            bytes,
            cap,
            full: false,
            export_offer_needed: false,
        };
        Figures {
            disk: i.disk,
            disk_low: i.disk.is_some_and(|d| d.below_floor()),
            keep: caps.map(|(bytes, caps)| self.keep(&i, hub, bytes, &caps)),
            classes: [
                other("fabric", held.fabric, caps.map(|(_, c)| c.fabric)),
                node(Class::Agent),
                node(Class::Heal),
                other("logs", held.logs, caps.map(|(_, c)| c.logs)),
            ],
            reclaims: i.reclaims,
        }
    }

    /// The file does not say which rule gave `keep_default`, so the figure tells: only a hub's
    /// passes 2 GiB, and a hub's is otherwise a quarter of the volume. A small hub whose free space
    /// decided it reads `linux`.
    fn keep(&self, i: &Inner, hub: bool, bytes: u64, caps: &Caps) -> Keep {
        let s = i.settings.as_ref();
        let default = s
            .and_then(StorageSettings::keep_default)
            .or(i.default)
            .unwrap_or(bytes);
        let quarter = i.disk.map(|d| d.total / 4);
        let rule = if s.is_some_and(|s| s.keep_bytes().is_some()) {
            Rule::User
        } else if self.termux {
            Rule::Termux
        } else if default > DEFAULT_KEEP_MAX || (hub && quarter == Some(default)) {
            Rule::Hub
        } else {
            Rule::Linux
        };
        Keep {
            bytes,
            default,
            effective: caps.effective(),
            rule,
        }
    }
}

/// §4.3 step 3 in the fabric's store. The first watermark ever set finds the built one: before it
/// `quota.transit` is written at its effective value (§4.2 item 4; the same value when a human set
/// one), so a stop between the two writes changes no quota.
fn apply_watermark(s: &mut Store, high: u64) -> store::Result<()> {
    let (now, want) = (s.watermarks()?, Watermarks::with_high(high));
    if now == want {
        return Ok(());
    }
    if now == Watermarks::with_high(DEFAULT_HIGH_WATERMARK) {
        let quota = s.quota(store::Class::Transit)?;
        s.set_quota(store::Class::Transit, quota)?;
    }
    s.set_watermarks(want)
}

/// Runs `f`, which waits on the disk, without holding a runtime worker (as `state::blocking`).
fn blocking<R>(f: impl FnOnce() -> R) -> R {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Waits for `f` on the pass's worker, handing the worker's other tasks on; `None` on a
/// current-thread runtime (a test's), which has nowhere to hand them.
fn wait<F: std::future::Future>(f: F) -> Option<F::Output> {
    use tokio::runtime::{Handle, RuntimeFlavor};
    let h = Handle::try_current().ok()?;
    (h.runtime_flavor() == RuntimeFlavor::MultiThread)
        .then(|| tokio::task::block_in_place(|| h.block_on(f)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::dashboard::api_v1::{ApiConfig, ApiState};
    use crate::daemon::dashboard::DashboardState;
    use crate::daemon::fabric::settings::Persisted;
    use crate::daemon::fabric::{FabricConfig, TcpTuning, FABRIC_DIR};
    use crate::daemon::meshtastic::MeshtasticConfig;
    use crate::daemon::state::legacy::{FINISHED, TASKS_NS};
    use crate::daemon::state::schema::ROW_OVERHEAD;
    use crate::daemon::state::service::Protected;
    use logs::Figure;
    use mesh111::keys::ModeS;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeSet;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::{mpsc, RwLock};
    use std::time::{Duration, Instant};
    use zeroize::Zeroizing;

    const KIB: u64 = 1 << 10;
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    thread_local! {
        /// What `statvfs` answers for the root, and for `state/origin/`; how often it was asked.
        static ROOT_DISK: Cell<Option<DiskSpace>> = const { Cell::new(None) };
        static ORIGIN_DISK: Cell<Option<DiskSpace>> = const { Cell::new(None) };
        static ASKED: Cell<u32> = const { Cell::new(0) };
        static LOGS: Cell<Figure> = const { Cell::new(Figure { files: 0, bytes: 0 }) };
        /// The logs the rings were told of in this run.
        static RING: RefCell<BTreeSet<PathBuf>> = const { RefCell::new(BTreeSet::new()) };
    }

    fn fake_disk(p: &Path) -> Option<DiskSpace> {
        ASKED.set(ASKED.get() + 1);
        if p.ends_with(origin::ORIGIN_DIR) {
            ORIGIN_DISK.get()
        } else {
            ROOT_DISK.get()
        }
    }

    fn fake_logs(_: &Path) -> Figure {
        LOGS.get()
    }

    fn fake_opened(log: &Path) {
        RING.with_borrow_mut(|r| r.insert(log.to_path_buf()));
    }

    /// The rings' figure over this run's logs: those that exist.
    fn ring(_: &Path) -> Figure {
        let there = |r: &BTreeSet<PathBuf>| r.iter().filter(|l| l.is_file()).count();
        Figure {
            files: RING.with_borrow(there) as u64,
            bytes: 0,
        }
    }

    fn layout(root: &Path) -> DaemonLayout {
        DaemonLayout {
            root: root.to_path_buf(),
            etc: root.join("etc"),
        }
    }

    fn disk(free: u64, total: u64) -> DiskSpace {
        DiskSpace { free, total }
    }

    fn cfg(dir: &Path) -> FabricConfig {
        FabricConfig {
            fabric_dir: dir.join(FABRIC_DIR),
            identity_dir: dir.join("identity"),
            state_dir: dir.join("state"),
            listen: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            tcp: TcpTuning::default(),
            hub_default: false,
            enroll_timeout: Duration::from_secs(5),
            housekeeping: Duration::from_secs(3600),
            shutdown_grace: Duration::from_secs(5),
            offer_host: None,
        }
    }

    fn handle(dir: &Path, hub_role: bool) -> Arc<FabricHandle> {
        let mut p = Persisted::default();
        p.fabric.hub_role = hub_role;
        FabricHandle::detached(cfg(dir), p)
    }

    /// One node: its root, its store and a fabric that is down.
    struct Node {
        dir: tempfile::TempDir,
        fabric: Arc<FabricHandle>,
        budget: Budget,
    }

    /// A budget as [`start`] makes it, on this thread's figures and before it begins.
    fn budget(root: &Path, fabric: &Arc<FabricHandle>) -> Budget {
        let keys = ModeS::new(Zeroizing::new([7u8; 32]), [0x5d; 32]);
        let service = StateService::of(Arc::new(NodeState::new(root, &keys)));
        let states = |s: &str| Protected::States([s.to_string()].into_iter().collect());
        service.declare(TALKS, states("open")).unwrap();
        service.declare(INCIDENTS, states("open")).unwrap();
        Budget {
            root: root.to_path_buf(),
            termux: false,
            hub_category: false,
            service,
            fabric: Arc::downgrade(fabric),
            disk: fake_disk,
            logs: fake_logs,
            opened: fake_opened,
            own_log: None,
            per_pass: RECLAIM_PER_PASS,
            file: Mutex::default(),
            inner: Mutex::default(),
        }
    }

    const TALKS: &str = "agent/conversations";
    const INCIDENTS: &str = "heal/incidents";
    /// What one [`Node::hold`] row counts.
    const ROW: u64 = 4 * KIB;

    impl Node {
        /// A node on a 100 GiB disk with 10 GiB free, no capped log.
        fn new() -> Node {
            ROOT_DISK.set(Some(disk(10 * GIB, 100 * GIB)));
            ORIGIN_DISK.set(None);
            LOGS.set(Figure::default());
            ASKED.set(0);
            RING.take();
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("state")).unwrap();
            let fabric = handle(dir.path(), false);
            let budget = budget(dir.path(), &fabric);
            Node {
                dir,
                fabric,
                budget,
            }
        }

        /// [`Node::new`] with `keep_bytes` such that the shares are `agent` 300 KiB and `heal` 100
        /// KiB (the fabric's 1200 KiB): `keep` = 1 MiB (the `logs` reserve) + 1600 KiB.
        fn small() -> Node {
            let n = Node::new();
            n.budget.refresh(None);
            n.keep(KEEP);
            n
        }

        fn keep(&self, bytes: u64) {
            let set = |s: &mut StorageSettings| s.set_keep_bytes(Some(bytes));
            self.budget.update(set).unwrap();
        }

        /// The daemon's next start on the same root.
        fn restart(&mut self) {
            RING.take();
            let logs = self.budget.logs;
            self.budget = budget(self.dir.path(), &self.fabric);
            self.budget.logs = logs;
            self.budget.begin(&layout(self.dir.path()));
        }

        fn state(&self) -> PathBuf {
            self.dir.path().join("state")
        }

        /// `rows` finished records of [`ROW`] bytes each in `ns`.
        fn hold(&self, ns: &str, rows: u64, state: &str) {
            let body = vec![7u8; (ROW - ROW_OVERHEAD) as usize];
            for n in 0..rows {
                let id = format!("{state}{n}");
                self.budget.service.put(ns, &id, state, &body).unwrap();
            }
        }

        /// The bytes of `class`'s records here (a `heal` reclaim adds its J3 marker elsewhere).
        fn used(&self, class: Class) -> u64 {
            let ns = [TALKS, INCIDENTS][at(class)];
            let totals = self.budget.service.usage().unwrap();
            totals.get(ns).map_or(0, |t| t.bytes)
        }

        /// A pass that finds `fabric` live bytes, on this thread's disk.
        fn pass(&self, fabric: impl Into<Option<u64>>) {
            let disk = ROOT_DISK.get();
            self.budget.on_pass(&PassCtx {
                disk,
                disk_low: disk.is_some_and(|d| d.below_floor()),
                fabric_live_bytes: fabric.into(),
                tick: 0,
            });
        }

        fn full(&self) -> [bool; 2] {
            Class::ALL.map(|c| self.budget.service.is_full(c))
        }

        fn needed(&self) -> [bool; 2] {
            let f = self.budget.figures();
            [
                f.classes[1].export_offer_needed,
                f.classes[2].export_offer_needed,
            ]
        }

        fn answer(&self) {
            for c in Class::ALL {
                self.budget.answer_offer(c).unwrap();
            }
        }
    }

    const KEEP: u64 = MIB + 1600 * KIB;

    fn file(state: &Path) -> String {
        std::fs::read_to_string(settings::path(state)).unwrap_or_default()
    }

    /// The file's inode: each write is a rename of a new one.
    fn inode(state: &Path) -> u64 {
        std::fs::metadata(settings::path(state)).unwrap().ino()
    }

    // ---- G14 (1): the default

    #[test]
    fn the_default_is_each_categorys_figure() {
        // Termux: min(2 GiB, 10 % of free)
        assert_eq!(default_keep(true, false, disk(10 * GIB, 64 * GIB)), GIB);
        assert_eq!(default_keep(true, false, disk(40 * GIB, 64 * GIB)), 2 * GIB);
        // a phone stays one with the hub role
        assert_eq!(default_keep(true, true, disk(10 * GIB, 64 * GIB)), GIB);
        // hub: min(25 % of the volume, the free space above the 1 % floor)
        let big = 1000 * GIB;
        assert_eq!(default_keep(false, true, disk(900 * GIB, big)), 250 * GIB);
        assert_eq!(default_keep(false, true, disk(110 * GIB, big)), 100 * GIB);
        // every other node: min(2 GiB, 15 % of free)
        assert_eq!(
            default_keep(false, false, disk(40 * GIB, 64 * GIB)),
            2 * GIB
        );
        assert_eq!(
            default_keep(false, false, disk(4 * GIB, 30 * GIB)),
            644_245_094,
            "15 % of 4 GiB"
        );
    }

    #[test]
    fn the_default_at_the_edges_of_a_disk() {
        for termux in [true, false] {
            assert_eq!(default_keep(termux, false, disk(0, GIB)), 0);
            let huge = disk(u64::MAX, u64::MAX);
            assert_eq!(default_keep(termux, false, huge), 2 * GIB);
        }
        // a tiny disk
        assert_eq!(
            default_keep(false, false, disk(60 * MIB, 64 * MIB)),
            9 * MIB
        );
        assert_eq!(
            default_keep(false, true, disk(60 * MIB, 64 * MIB)),
            16 * MIB
        );
        // a hub's at its floor and below it, and past what the file can say
        assert_eq!(default_keep(false, true, disk(GIB, 100 * GIB)), 0);
        assert_eq!(default_keep(false, true, disk(5 * MIB, 100 * GIB)), 0);
        assert_eq!(
            default_keep(false, true, disk(u64::MAX, u64::MAX)),
            settings::MAX_BYTES
        );
        assert_eq!(percent(u64::MAX, 100), u64::MAX, "no overflow");
        assert_eq!(percent(u64::MAX, 90), 16_602_069_666_338_596_453);
    }

    #[test]
    fn the_first_start_writes_the_default_once_and_nothing_recomputes_it() {
        let mut n = Node::new();
        n.budget.refresh(None);
        let want = 1_610_612_736; // 15 % of 10 GiB
        assert_eq!(
            file(&n.state()),
            format!("{{\"schema\":1,\"keep_default\":{want}}}\n")
        );
        let (first, asked) = (inode(&n.state()), ASKED.get());
        assert_eq!(asked, 1, "one statvfs");
        // another disk, passes, a restart: the figure stays, and no statvfs is taken for it
        ROOT_DISK.set(Some(disk(90 * GIB, 100 * GIB)));
        n.pass(0);
        n.pass(0);
        n.restart();
        n.pass(0);
        // the hub role turned on later
        n.fabric = handle(n.dir.path(), true);
        n.restart();
        n.pass(0);
        assert_eq!((inode(&n.state()), ASKED.get()), (first, asked));
        let keep = n.budget.figures().keep.unwrap();
        assert_eq!((keep.bytes, keep.default), (want, want));
        assert_eq!(keep.rule, Rule::Linux, "the page suggests 25 %");
    }

    #[test]
    fn each_kind_of_node_stores_its_own_default_and_says_which_rule_gave_it() {
        let (roomy, tight) = (disk(90 * GIB, 100 * GIB), disk(21 * GIB, 100 * GIB));
        for (termux, category, role, on, rule, want) in [
            (true, false, false, roomy, Rule::Termux, 2 * GIB),
            (false, true, false, roomy, Rule::Hub, 25 * GIB),
            (false, false, true, roomy, Rule::Hub, 25 * GIB),
            (false, false, true, tight, Rule::Hub, 20 * GIB),
            (false, false, false, roomy, Rule::Linux, 2 * GIB),
        ] {
            let mut n = Node::new();
            ROOT_DISK.set(Some(on));
            n.fabric = handle(n.dir.path(), role);
            n.budget = budget(n.dir.path(), &n.fabric);
            n.budget.termux = termux;
            n.budget.hub_category = category;
            n.budget.refresh(None);
            n.pass(0);
            let keep = n.budget.figures().keep.unwrap();
            assert_eq!((keep.bytes, keep.rule), (want, rule));
            let stored = settings::load(&n.state()).unwrap().settings.keep_default();
            assert_eq!(stored, Some(want));
            n.keep(GIB);
            let keep = n.budget.figures().keep.unwrap();
            assert_eq!(
                (keep.bytes, keep.default, keep.rule),
                (GIB, want, Rule::User)
            );
        }
    }

    #[test]
    fn a_failing_statvfs_stores_nothing_and_the_first_that_answers_does() {
        let n = Node::new();
        ROOT_DISK.set(None);
        n.budget.refresh(None);
        n.hold(TALKS, 2, "closed");
        n.pass(u64::MAX);
        assert_eq!(file(&n.state()), "", "no figure, no write");
        assert_eq!(n.full(), [false; 2], "and nothing is over an unknown keep");
        assert_eq!(n.budget.figures().keep, None);
        // one that answers with a disk below its floor: a budget, and still nothing stored
        ROOT_DISK.set(Some(disk(GIB / 2, 100 * GIB)));
        n.pass(0);
        assert_eq!(n.budget.figures().keep.unwrap().default, 80_530_636);
        assert_eq!(file(&n.state()), "");
        ROOT_DISK.set(Some(disk(10 * GIB, 100 * GIB)));
        n.pass(0);
        assert_eq!(n.budget.figures().keep.unwrap().default, 1_610_612_736);
        assert!(file(&n.state()).contains("1610612736"));
        // a filesystem that says it has no size says nothing
        assert_eq!(disk_of(Path::new("/proc")), None);
    }

    #[test]
    fn a_default_taken_below_the_floor_holds_for_the_run_and_is_not_stored() {
        let mut n = Node::new();
        ROOT_DISK.set(Some(disk(512 * MIB, 100 * GIB)));
        n.fabric = handle(n.dir.path(), true);
        n.restart();
        n.pass(0);
        assert_eq!(n.budget.figures().keep.unwrap().bytes, 0, "a hub's");
        assert!(n.budget.figures().disk_low);
        ROOT_DISK.set(Some(disk(600 * MIB, 100 * GIB)));
        n.pass(0);
        assert_eq!(file(&n.state()), "");
        assert_eq!(ASKED.get(), 1, "the start's: a full disk costs a pass none");
        ROOT_DISK.set(Some(disk(60 * GIB, 100 * GIB)));
        n.pass(0);
        assert_eq!(n.budget.figures().keep.unwrap().bytes, 25 * GIB);
        assert!(file(&n.state()).contains("26843545600"));
        n.pass(0);
        assert_eq!(ASKED.get(), 2, "and one for the figure that is stored");
    }

    #[test]
    fn settings_that_cannot_be_read_hold_the_budget_still() {
        let n = Node::new();
        // `state` is a file: nothing in it can be read (ENOTDIR)
        std::fs::remove_dir(n.state()).unwrap();
        std::fs::write(n.state(), b"").unwrap();
        n.hold(TALKS, 3, "closed");
        n.answer();
        ROOT_DISK.set(Some(disk(0, GIB)));
        n.pass(u64::MAX);
        assert_eq!((n.used(Class::Agent), n.full()), (3 * ROW, [false; 2]));
        assert_eq!(n.budget.figures().keep, None);
        assert_eq!(
            n.budget.fit(Takes::ComponentCache, 1, 0),
            Err(NoFit::Unknown(NO_KEEP))
        );
        // an invalid file that cannot be moved aside is a human's too
        std::fs::remove_file(n.state()).unwrap();
        std::fs::create_dir(n.state()).unwrap();
        loop {
            std::fs::write(settings::path(&n.state()), b"{").unwrap();
            let l = settings::load(&n.state()).unwrap();
            if l.invalid.unwrap().moved_to.is_none() {
                break;
            }
        }
        n.pass(u64::MAX);
        assert_eq!((n.used(Class::Agent), n.full()), (3 * ROW, [false; 2]));
        assert_eq!(file(&n.state()), "{");
        // repaired: the next pass goes on
        std::fs::write(settings::path(&n.state()), b"{\"schema\":1}").unwrap();
        ROOT_DISK.set(Some(disk(10 * GIB, 100 * GIB)));
        n.pass(0);
        assert!(n.budget.figures().keep.is_some());
    }

    // ---- the arithmetic

    /// `s` with `keep_bytes` a human set.
    fn set(keep: u64) -> StorageSettings {
        let mut s = StorageSettings::default();
        s.set_keep_bytes(Some(keep)).unwrap();
        s
    }

    #[test]
    fn the_shares_at_keep_2_gib_with_two_capped_logs() {
        let (s, logs) = (StorageSettings::default(), Figure { files: 2, bytes: 0 });
        let c = Caps::of(2 * GIB, logs.reserve(s.log_max_file_bytes()), &s);
        assert_eq!(c.logs, 13 * MIB, "2 × 4 MiB × 1.5, plus 1 MiB");
        // of the 2035 MiB that are left
        assert_eq!(c.fabric, 1_600_389_120, "3/4: 1526.25 MiB, 1.49 GiB");
        assert_eq!(c.agent + c.heal, 533_463_040, "1/4: 508.75 MiB");
        assert_eq!(c.heal, 133_365_760, "a quarter of it: 127.1875 MiB");
        assert_eq!(c.agent, 400_097_280, "the rest: 381.5625 MiB");
        assert_eq!(c.effective(), 2 * GIB);
    }

    #[test]
    fn the_caps_pass_a_keep_under_695_mib_until_a_human_sets_it() {
        let (s, logs) = (StorageSettings::default(), 13 * MIB);
        // 3/4 of the rest is 512 MiB at a keep of 13 + 682.67 MiB
        for (keep, over) in [
            (696 * MIB, 0),
            (695 * MIB, 512 * KIB), // the share: 511.5 MiB
            (600 * MIB, 512 * MIB - 461_635_584),
            (13 * MIB, 512 * MIB),
            (0, 525 * MIB),
        ] {
            let c = Caps::of(keep, logs, &s);
            assert!(c.fabric >= 512 * MIB, "never below the built figure");
            assert_eq!(c.effective(), keep + over, "at {keep}");
        }
        assert_eq!(Caps::of(600 * MIB, logs, &s).effective(), 704_380_928);
        // once a human set it, the share is the share
        let c = Caps::of(600 * MIB, logs, &set(600 * MIB));
        assert_eq!((c.fabric, c.effective()), (461_635_584, 600 * MIB));
    }

    #[test]
    fn a_cap_of_its_own_replaces_that_share_only() {
        let mut s = set(2 * GIB);
        let shares = Caps::of(2 * GIB, 13 * MIB, &s);
        s.set_cap(Class::Heal, Some(32 * MIB)).unwrap();
        let c = Caps::of(2 * GIB, 13 * MIB, &s);
        assert_eq!(c.heal, 32 * MIB);
        assert_eq!((c.agent, c.fabric), (shares.agent, shares.fabric));
        assert_eq!(c.effective(), 2 * GIB - shares.heal + 32 * MIB);
        s.set_cap(Class::Agent, Some(GIB)).unwrap();
        assert_eq!(Caps::of(2 * GIB, 13 * MIB, &s).agent, GIB);
    }

    #[test]
    fn the_shares_of_no_room_and_of_all_of_it() {
        // the logs' reserve alone passes keep
        let c = Caps::of(12 * MIB, 13 * MIB, &set(12 * MIB));
        assert_eq!((c.fabric, c.agent, c.heal), (0, 0, 0));
        assert_eq!(c.effective(), 13 * MIB);
        let c = Caps::of(u64::MAX, 0, &set(GIB));
        assert_eq!(c.effective(), u64::MAX, "no byte lost, no overflow");
        let mut s = set(GIB);
        s.set_cap(Class::Agent, Some(settings::MAX_BYTES)).unwrap();
        assert_eq!(Caps::of(GIB, u64::MAX, &s).effective(), u64::MAX);
        let all = Held {
            fabric: u64::MAX,
            logs: 1,
            unread: 5,
            ..Held::default()
        };
        assert_eq!(all.total(), u64::MAX);
    }

    // ---- G14 (2), (9): the watermark

    /// A live fabric in `dir`.
    async fn live(dir: &Path) -> Arc<FabricHandle> {
        let layout = DaemonLayout {
            root: dir.to_path_buf(),
            etc: dir.join("etc"),
        };
        let mut c = ApiConfig::new(layout, false);
        c.persist_auth = false;
        let api = ApiState::new(Arc::new(RwLock::new(DashboardState::new("t"))), c);
        let identity = crate::identity::generate(&dir.join("identity")).unwrap();
        let h = fabric::start(cfg(dir), Some(identity), &api).await;
        assert!(h.running(), "{:?}", h.down_reason());
        h
    }

    /// The fabric's watermarks and its Transit quota.
    async fn marks(h: &FabricHandle) -> (u64, u64, Option<u64>) {
        let read = |s: &mut Store| -> store::Result<_> {
            let w = s.watermarks()?;
            Ok((w.high, w.low, s.quota(store::Class::Transit)?))
        };
        h.fabric().unwrap().with_store(read).await.unwrap().unwrap()
    }

    async fn on_store(h: &FabricHandle, f: fn(&mut Store) -> store::Result<()>) {
        h.fabric().unwrap().with_store(f).await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_watermark_is_the_share_and_is_written_once_per_change() {
        let mut n = Node::new();
        let h = live(n.dir.path()).await;
        n.fabric = Arc::clone(&h);
        n.restart();
        assert_eq!(marks(&h).await, (512 * MIB, 448 * MIB, Some(128 * MIB)));

        // keep 1.5 GiB (15 % of 10 GiB), the reserve 1 MiB: 3/4 of 1535 MiB
        n.pass(0);
        let high = 1_207_173_120;
        let low = high - high / 8;
        assert_eq!(marks(&h).await, (high, low, Some(128 * MIB)));

        // no write while nothing changed: what another hand wrote stays, over a restart too
        on_store(&h, |s| s.set_watermarks(Watermarks { high: 7, low: 7 })).await;
        n.pass(0);
        n.pass(0);
        assert_eq!(marks(&h).await, (7, 7, Some(128 * MIB)));
        n.restart();
        n.pass(0);
        assert_eq!(marks(&h).await.0, high, "a start compares once");

        // a change of keep: one write; the Transit quota was pinned by the first one only
        on_store(&h, |s| s.set_quota(store::Class::Transit, Some(MIB))).await;
        n.keep(MIB + 400 * MIB);
        n.pass(0);
        assert_eq!(marks(&h).await, (300 * MIB, 2625 * MIB / 10, Some(MIB)));

        // a change of the logs' reserve is a change of the share: one more capped log, 6 MiB
        LOGS.set(Figure { files: 1, bytes: 0 });
        n.pass(0);
        assert_eq!(marks(&h).await.0, 295 * MIB + MIB / 2);
        h.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restart_over_the_same_logs_leaves_the_watermark_alone() {
        let mut n = Node::new();
        let h = live(n.dir.path()).await;
        n.fabric = Arc::clone(&h);
        n.budget.logs = ring;
        n.restart();
        let at = layout(n.dir.path());
        let children = [paths::agent_log(&at), probe::rnsd_log(&at)];
        n.pass(0);
        assert_eq!(marks(&h).await.0, 1_207_173_120, "no log yet: 1 MiB");
        for log in &children {
            std::fs::create_dir_all(log.parent().unwrap()).unwrap();
            std::fs::write(log, b"").unwrap();
            fake_opened(log);
        }
        n.pass(0);
        let high = 1_197_735_936; // 3/4 of 1536 MiB less 13 MiB
        assert_eq!(marks(&h).await.0, high);
        // the next run's first pass, before any child opened its log, and one after each did
        n.restart();
        n.pass(0);
        assert_eq!(marks(&h).await.0, high);
        for log in &children {
            fake_opened(log);
            n.pass(0);
            assert_eq!(marks(&h).await.0, high);
        }
        h.shutdown().await;
    }

    #[test]
    fn a_start_finds_every_childs_log_and_no_other_file() {
        let dir = tempfile::tempdir().unwrap();
        let at = layout(dir.path());
        assert_eq!(logs_there(&at), Vec::<PathBuf>::new());
        let reader = MeshtasticConfig::production(&at, false).reader_log;
        let own = [
            "agent/111-agent.log",
            "agent/llama-server.log",
            "rns/rnsd.log",
            "meshtastic/meshmud.log",
            reader.strip_prefix(dir.path()).unwrap().to_str().unwrap(),
            "bridge/deltachat/deltachat.log",
            "bridge/lxmf/lxmf.log",
        ];
        let others = [
            "agent/events.jsonl",
            "agent/other.log",
            "bridge/deltachat/core.log",
            "bridge/lxmf/lxmf.log.1",
        ];
        for name in own.iter().chain(&others) {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        // a link is neither rotated nor counted
        std::fs::create_dir(dir.path().join("bridge/simplex")).unwrap();
        let link = dir.path().join("bridge/simplex/simplex.log");
        std::os::unix::fs::symlink(dir.path().join("agent/other.log"), link).unwrap();
        assert_eq!(logs_there(&at), own.map(|name| dir.path().join(name)));
    }

    /// On Termux the daemon's stderr is a file outside the root, which only `run` names: the rings
    /// are told of it as of a child's log.
    #[test]
    fn a_start_on_termux_finds_the_daemons_own_log() {
        let run = include_str!("../../../../../termux/sv/111node/run");
        let path = crate::config::TERMUX_LOG;
        let under = path
            .strip_prefix("/data/data/com.termux/files/usr/")
            .unwrap();
        assert!(run.contains("PREFIX=${PREFIX:-/data/data/com.termux/files/usr}\n"));
        assert!(
            run.contains(&format!("\nLOG=\"$PREFIX/{under}\"\n")),
            "{under}"
        );
        assert!(run.contains("\nexec >>\"$LOG\" 2>&1\n"), "appended to");

        let mut n = Node::new();
        let at = layout(n.dir.path());
        let real = Budget::new(&at, n.budget.service.store(), None, &n.fabric);
        let named = real.own_log.as_deref();
        assert_eq!(named, real.termux.then_some(Path::new(path)));

        let own = n.dir.path().join("111node.log");
        let told = || RING.with_borrow(|r| r.contains(&own));
        n.budget.own_log = Some(own.clone());
        n.budget.begin(&at);
        assert!(!told(), "there is none");
        std::os::unix::fs::symlink("/dev/null", &own).unwrap();
        n.budget.begin(&at);
        assert!(!told(), "a link");
        std::fs::remove_file(&own).unwrap();
        std::fs::write(&own, b"111node: starting\n").unwrap();
        n.budget.begin(&at);
        assert!(told());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_watermark_is_never_below_the_built_one_while_no_human_set_keep() {
        let mut n = Node::new();
        ROOT_DISK.set(Some(disk(GIB, 30 * GIB)));
        let h = live(n.dir.path()).await;
        n.fabric = Arc::clone(&h);
        n.restart();
        // Transit unset is a quarter of the high mark; still unset after a pass that wrote nothing
        n.pass(0);
        let keep = n.budget.figures().keep.unwrap();
        assert_eq!(keep.bytes, 161_061_273, "15 % of 1 GiB");
        assert_eq!(marks(&h).await.0, 512 * MIB);
        assert!(keep.effective > keep.bytes);
        on_store(&h, |s| s.set_watermarks(Watermarks::with_high(GIB))).await;
        assert_eq!(marks(&h).await.2, Some(256 * MIB), "not pinned yet");
        h.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn step_3_waits_for_the_fabric_and_the_reclaim_does_not() {
        let mut n = Node::small();
        let h = live(n.dir.path()).await;
        n.fabric = Arc::clone(&h);
        n.restart();
        n.hold(TALKS, 100, "closed");
        n.hold(INCIDENTS, 60, "closed");
        n.answer();
        // fabric down: no live bytes in the pass
        LOGS.set(Figure {
            files: 0,
            bytes: 3 * MIB,
        });
        n.pass(None);
        assert_eq!(marks(&h).await.0, 512 * MIB, "step 3 waited");
        assert_eq!(n.used(Class::Heal), 22 * ROW);
        assert_eq!(n.used(Class::Agent), 67 * ROW);
        n.pass(0);
        assert_eq!(marks(&h).await.0, 1200 * KIB, "the first live pass sets it");
        h.shutdown().await;
    }

    // ---- G14 (3), (4): the reclaim

    /// The fabric's live bytes that put a [`Node::small`] with `held` bytes of its own `by` over.
    fn over_by(by: u64, held: u64) -> u64 {
        KEEP + by - held
    }

    #[test]
    fn a_class_over_its_share_is_left_alone_while_under_keep() {
        let n = Node::small();
        n.hold(TALKS, 100, "closed"); // 400 KiB of 300
        n.hold(INCIDENTS, 60, "closed"); // 240 KiB of 100
        n.answer();
        n.pass(over_by(0, 160 * ROW));
        assert_eq!(n.used(Class::Agent), 100 * ROW);
        assert_eq!(n.used(Class::Heal), 60 * ROW);
        assert_eq!((n.full(), n.needed()), ([false; 2], [false; 2]));
        assert_eq!(n.budget.figures().reclaims, 0);
    }

    #[test]
    fn nothing_goes_before_the_offer_and_the_class_is_full_until_it_went() {
        let n = Node::small();
        n.hold(TALKS, 100, "closed");
        n.hold(INCIDENTS, 10, "closed"); // 40 KiB: under its low mark
        let fabric = over_by(1, 110 * ROW);
        n.pass(fabric);
        n.pass(fabric);
        assert_eq!(n.used(Class::Agent), 100 * ROW, "nothing before the offer");
        assert_eq!((n.full(), n.needed()), ([true, false], [true, false]));
        assert!(matches!(
            n.budget.service.put(TALKS, "new", "closed", b"x"),
            Err(ServiceError::Full(Class::Agent))
        ));
        // answered: full until the pass made the room
        n.answer();
        assert_eq!((n.full(), n.needed()), ([true, false], [false; 2]));
        n.pass(fabric);
        // 90 % of 300 KiB is 67.5 rows
        assert_eq!(n.used(Class::Agent), 67 * ROW);
        assert_eq!(n.used(Class::Heal), 10 * ROW);
        assert_eq!((n.full(), n.budget.figures().reclaims), ([false; 2], 1));
    }

    #[test]
    fn full_ends_when_the_budget_has_room_again() {
        let n = Node::small();
        n.hold(TALKS, 100, "closed");
        n.pass(over_by(1, 100 * ROW));
        assert_eq!(n.full(), [true, false]);
        n.pass(0);
        assert_eq!((n.full(), n.needed()), ([false; 2], [false; 2]));
        assert_eq!(n.used(Class::Agent), 100 * ROW);
    }

    #[test]
    fn the_class_furthest_over_its_share_goes_first_and_the_next_only_if_needed() {
        // agent 25 rows over its 75, heal 35 over its 25
        let build = || {
            let n = Node::small();
            n.hold(TALKS, 100, "closed");
            n.hold(INCIDENTS, 60, "closed");
            n.answer();
            n
        };
        let n = build();
        n.pass(over_by(1, 160 * ROW));
        assert_eq!(n.used(Class::Heal), 22 * ROW, "to 90 % of 100 KiB");
        assert_eq!(n.used(Class::Agent), 100 * ROW, "under keep again");
        // its 38 rows are not enough: the other goes too
        let n = build();
        n.pass(over_by(39 * ROW, 160 * ROW));
        assert_eq!(n.used(Class::Heal), 22 * ROW);
        assert_eq!(n.used(Class::Agent), 67 * ROW);
        // the order is the excess, not the class: a cap of its own turns it round
        let n = build();
        let caps = |s: &mut StorageSettings| s.set_cap(Class::Agent, Some(50 * ROW));
        n.budget.update(caps).unwrap();
        n.pass(over_by(1, 160 * ROW));
        assert_eq!(n.used(Class::Agent), 45 * ROW);
        assert_eq!(n.used(Class::Heal), 60 * ROW);
    }

    #[test]
    fn below_the_floor_the_classes_reclaim_under_keep_until_it_is_clear() {
        let build = |free| {
            let n = Node::small();
            n.hold(TALKS, 100, "closed");
            n.hold(INCIDENTS, 60, "closed");
            n.answer();
            ROOT_DISK.set(Some(disk(free, 100 * GIB)));
            n.pass(0);
            assert!(n.budget.figures().disk_low);
            n
        };
        let floor = GIB;
        // one byte short: what the first class frees clears it
        let n = build(floor - 1);
        assert_eq!(n.used(Class::Heal), 22 * ROW);
        assert_eq!(n.used(Class::Agent), 100 * ROW);
        // far below: both, and no further than their low marks however long it lasts
        let n = build(0);
        n.pass(0);
        assert_eq!(n.used(Class::Heal), 22 * ROW);
        assert_eq!(n.used(Class::Agent), 67 * ROW);
        assert_eq!(n.full(), [false; 2]);
        // at the floor it is not low
        ROOT_DISK.set(Some(disk(floor, 100 * GIB)));
        n.pass(0);
        assert!(!n.budget.figures().disk_low);
    }

    #[test]
    fn a_keep_lowered_below_what_is_held_is_reclaimed_over_the_passes() {
        let mut n = Node::small();
        n.hold(TALKS, 74, "closed");
        n.hold(INCIDENTS, 24, "closed");
        n.answer();
        n.pass(0);
        assert_eq!(n.used(Class::Agent), 74 * ROW, "held in full");
        // below the logs' reserve: every share is 0
        n.budget.per_pass = 40 * ROW;
        n.keep(MIB / 2);
        LOGS.set(Figure {
            files: 0,
            bytes: MIB / 2,
        });
        n.pass(0);
        assert_eq!(n.used(Class::Agent), 34 * ROW, "at most 40 rows a pass");
        assert_eq!(n.used(Class::Heal), 24 * ROW);
        n.pass(0);
        n.pass(0);
        assert_eq!((n.used(Class::Agent), n.used(Class::Heal)), (0, 0));
        assert_eq!(n.full(), [false; 2]);
    }

    #[test]
    fn a_tasks_working_tree_goes_in_the_pass_that_deletes_its_record() {
        let n = Node::small();
        assert!(reclaim::start(n.budget.service.store()).is_none());
        let work = n.dir.path().join("agent/work");
        let body = format!("{{\"pad\":\"{}\"}}", "x".repeat(4000));
        for id in 0..100 {
            let id = format!("t{id}");
            n.budget
                .service
                .put(TASKS_NS, &id, FINISHED[0], body.as_bytes())
                .unwrap();
            std::fs::create_dir_all(work.join(&id).join("src")).unwrap();
            std::fs::write(work.join(&id).join("src/main"), "x").unwrap();
        }
        let left = || n.budget.service.usage().unwrap()[TASKS_NS].rows;
        let trees = || {
            let names = std::fs::read_dir(&work).unwrap();
            let of_a_task = |e: &std::fs::DirEntry| e.file_name() != ".reclaim";
            names.flatten().filter(of_a_task).count() as u64
        };
        n.answer();
        n.pass(KEEP);
        assert!((1..100).contains(&left()), "{} left", left());
        assert_eq!(trees(), left(), "the others' trees stand");
        let trash = std::fs::read_dir(work.join(".reclaim")).unwrap();
        assert_eq!(trash.count(), 0, "none waits for the next start");
    }

    #[test]
    fn a_reclaim_that_can_remove_nothing_is_not_repeated_on_every_pass() {
        let n = Node::small();
        n.hold(TALKS, 100, "open"); // in use, all of it
        let fabric = over_by(1, 100 * ROW);
        n.pass(fabric);
        n.answer();
        let store = n.budget.service.store();
        let ctx = |pass: u64| PassCtx {
            disk: ROOT_DISK.get(),
            fabric_live_bytes: Some(fabric),
            tick: pass * PRUNE_EVERY,
            ..PassCtx::default()
        };
        n.budget.on_pass(&ctx(1));
        assert_eq!(n.used(Class::Agent), 100 * ROW);
        assert!(n.full()[0], "answered, and no room made");
        while store.is_open() {
            store.on_pass();
        }
        for pass in 2..33 {
            n.budget.on_pass(&ctx(pass));
            assert!(!store.is_open(), "pass {pass} opened the store");
        }
        n.budget.on_pass(&ctx(33));
        assert!(store.is_open(), "tried again after 32");
        // one row that may go is another figure: tried at once
        n.budget.service.set_full(Class::Agent, false);
        n.hold(TALKS, 1, "closed");
        n.budget.on_pass(&ctx(34));
        assert_eq!((n.used(Class::Agent), n.full()), (100 * ROW, [false; 2]));
    }

    #[test]
    fn the_pass_opens_the_store_only_to_reclaim() {
        let mut n = Node::small();
        n.hold(TALKS, 100, "closed");
        n.answer();
        n.restart();
        n.pass(0);
        n.pass(KEEP / 2);
        let store = n.budget.service.store();
        assert!(!store.is_open() && store.totals().is_none());
        // the file's size stands for the totals until they are needed
        let size = store.file_bytes().unwrap();
        n.pass(KEEP - size);
        assert!(!n.budget.service.store().is_open(), "at keep");
        n.pass(KEEP - size + 1);
        let store = n.budget.service.store();
        assert!(store.is_open(), "over it: read them");
        assert!(size > 100 * ROW, "and they are less than the file");
        assert_eq!(n.used(Class::Agent), 100 * ROW, "so nothing went");
        n.pass(over_by(1, 100 * ROW));
        assert_eq!(
            n.used(Class::Agent),
            67 * ROW,
            "the answer outlived the start"
        );
    }

    #[test]
    fn a_node_that_never_stored_anything_gets_no_store() {
        let n = Node::small();
        ROOT_DISK.set(Some(disk(0, 100 * GIB)));
        n.pass(u64::MAX);
        n.pass(None);
        assert_eq!((n.full(), n.needed()), ([false; 2], [false; 2]));
        assert!(!n.budget.service.store().path().exists());
        assert!(!n.budget.offered(Class::Agent).unwrap());
        assert!(!n.budget.service.store().path().exists(), "nor by a read");
    }

    #[test]
    fn an_offer_is_answered_per_class_and_once() {
        let mut n = Node::small();
        assert!(!n.budget.offered(Class::Agent).unwrap());
        n.budget.answer_offer(Class::Agent).unwrap();
        n.budget.answer_offer(Class::Agent).unwrap();
        n.restart();
        assert!(n.budget.offered(Class::Agent).unwrap());
        assert!(!n.budget.offered(Class::Heal).unwrap());
    }

    // ---- §4.6

    #[test]
    fn a_file_fits_above_the_floor_and_the_unused_budget() {
        let d = disk(10 * GIB, 100 * GIB); // the floor 1 GiB
        let most = 10 * GIB - GIB - 2 * GIB;
        let fit = |size, sidecar| fits(d, 2 * GIB, size, sidecar);
        let want = Fit {
            free: 10 * GIB,
            free_after: GIB,
        };
        assert_eq!(fit(most - MIB, MIB), Ok(want), "to the byte");
        assert_eq!(
            fit(most - MIB + 1, MIB),
            Err(NoFit::Space {
                needed: 10 * GIB + 1,
                free: 10 * GIB
            })
        );
        assert!(fit(most - MIB, MIB + 1).is_err(), "the sidecar counts");
        // no unused budget, a disk at its floor, one below it, a tiny one
        assert_eq!(fits(d, 0, 9 * GIB, 0).unwrap().free_after, GIB);
        assert!(fits(disk(GIB, 100 * GIB), 0, 0, 0).is_ok());
        assert!(fits(disk(GIB, 100 * GIB), 0, 1, 0).is_err());
        assert!(fits(disk(GIB - 1, 100 * GIB), 0, 0, 0).is_err());
        assert!(fits(disk(100, 101), 0, 98, 0).is_ok(), "the floor is 2");
        assert!(fits(disk(100, 101), 0, 99, 0).is_err());
        // a size from a foreign catalogue cannot wrap
        for (size, sidecar, unused) in [
            (u64::MAX, 0, 0),
            (u64::MAX, u64::MAX, u64::MAX),
            (1, u64::MAX, 0),
            (u64::MAX - GIB, 1, 0),
        ] {
            assert_eq!(
                fits(d, unused, size, sidecar),
                Err(NoFit::Space {
                    needed: u64::MAX,
                    free: 10 * GIB
                })
            );
        }
        assert!(matches!(
            fits(disk(0, 0), 0, 0, 0),
            Err(NoFit::Unknown(NO_DISK))
        ));
    }

    #[test]
    fn the_fit_reserves_what_the_budget_has_not_used() {
        let n = Node::small();
        n.hold(TALKS, 100, "closed");
        LOGS.set(Figure {
            files: 0,
            bytes: 100 * KIB,
        });
        n.pass(500 * KIB);
        // unused: 2624 KiB less 500, 100 and 400 KiB
        let unused = 1624 * KIB;
        let most = 10 * GIB - GIB - unused;
        for takes in [Takes::Origin, Takes::ComponentCache] {
            let fit = n.budget.fit(takes, most, 0).unwrap();
            assert_eq!(fit.free_after, GIB);
            assert!(n.budget.fit(takes, most, 1).is_err());
            // the same, from the figures a verb has
            fit_with(fake_disk, n.dir.path(), takes, || Ok(unused), most, 0).unwrap();
        }
        // over keep: nothing more is reserved, and nothing is given back
        n.pass(GIB);
        assert!(n.budget.fit(Takes::Origin, 9 * GIB, 0).is_ok());
        assert!(n.budget.fit(Takes::Origin, 9 * GIB, 1).is_err());
        ROOT_DISK.set(None);
        assert_eq!(
            n.budget.fit(Takes::Origin, 0, 0),
            Err(NoFit::Unknown(NO_DISK))
        );
        // on the real disk
        assert!(fit_in(n.dir.path(), Takes::Origin, (0, 0), 1 << 62, 0).is_err());
    }

    #[test]
    fn a_dataset_on_its_own_filesystem_reserves_that_ones_floor_only() {
        let n = Node::small();
        n.pass(0);
        let dir = origin::dir(&n.state());
        assert_eq!(n.budget.fit(Takes::Origin, 0, 0).unwrap().free, 10 * GIB);
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(origin_disk(n.dir.path()), Ok(None), "the root's");
        std::fs::remove_dir(&dir).unwrap();
        // another `st_dev` under that name, as a mount there is
        std::os::unix::fs::symlink("/proc", &dir).unwrap();
        let own = disk(50 * GIB, 200 * GIB); // the floor 2 GiB
        ORIGIN_DISK.set(Some(own));
        let origin = |size| n.budget.fit(Takes::Origin, size, 0);
        assert_eq!(
            origin(48 * GIB),
            Ok(Fit {
                free: 50 * GIB,
                free_after: 2 * GIB
            })
        );
        assert!(origin(48 * GIB + 1).is_err());
        // the root's budget and its free space do not count, those of a component's file do
        ROOT_DISK.set(Some(disk(0, 100 * GIB)));
        assert!(origin(48 * GIB).is_ok());
        assert!(n.budget.fit(Takes::ComponentCache, 1, 0).is_err());
        ORIGIN_DISK.set(None);
        assert_eq!(origin(1), Err(NoFit::Unknown(NO_DISK)));
    }

    // ---- the figures and the start

    #[test]
    fn the_figures_are_the_four_classes_with_their_caps() {
        let n = Node::small();
        n.hold(TALKS, 3, "closed");
        n.hold(INCIDENTS, 2, "closed");
        LOGS.set(Figure {
            files: 0,
            bytes: 11,
        });
        n.pass(5);
        n.pass(None);
        let f = n.budget.figures();
        let line = f.classes.map(|c| (c.id, c.bytes, c.cap.unwrap()));
        assert_eq!(
            line,
            [
                ("fabric", 5, 1200 * KIB), // the last pass that knew it
                ("agent", 3 * ROW, 300 * KIB),
                ("heal", 2 * ROW, 100 * KIB),
                ("logs", 11, MIB),
            ]
        );
        assert_eq!(f.keep.unwrap().effective, KEEP);
        assert_eq!(f.disk, ROOT_DISK.get());
        for (rule, name) in [
            (Rule::Termux, "termux"),
            (Rule::Hub, "hub"),
            (Rule::Linux, "linux"),
            (Rule::User, "user"),
        ] {
            assert_eq!(serde_json::to_value(rule).unwrap(), name);
        }
    }

    #[test]
    fn a_change_of_the_settings_is_in_force_at_once_and_a_refused_one_is_not() {
        let n = Node::small();
        let before = file(&n.state());
        let refused = |s: &mut StorageSettings| s.set_keep_bytes(Some(u64::MAX));
        assert!(matches!(
            n.budget.update(refused),
            Err(UpdateError::Change(_))
        ));
        assert_eq!(file(&n.state()), before);
        assert_eq!(n.budget.figures().keep.unwrap().bytes, KEEP);
        let clear = |s: &mut StorageSettings| {
            assert!(n.budget.inner.try_lock().is_ok(), "no figure waits for it");
            s.set_keep_bytes(None)
        };
        assert!(n.budget.update(clear).unwrap().1);
        let keep = n.budget.figures().keep.unwrap();
        assert_eq!((keep.bytes, keep.rule), (1_610_612_736, Rule::Linux));
        assert!(!n.budget.update(clear).unwrap().1, "no change, no write");
    }

    #[test]
    fn the_settings_in_force_are_told_while_the_file_is_written() {
        let n = Node::new();
        assert!(n.budget.settings().is_none(), "not read yet");
        n.budget.refresh(None);
        let in_force = || n.budget.settings().unwrap();
        assert_eq!(in_force().keep_default(), Some(1_610_612_736));
        let set = |s: &mut StorageSettings| {
            // under the file's lock, as the write after it is
            assert!(n.budget.inner.try_lock().is_ok(), "no reader waits for it");
            assert_eq!(in_force().keep_bytes(), None, "what held before");
            s.set_keep_bytes(Some(KEEP))
        };
        n.budget.update(set).unwrap();
        assert_eq!(in_force().keep_bytes(), Some(KEEP));
    }

    /// While another hand holds the settings file, a pass that reads it, and one that stores the
    /// default, keep neither the figures nor the worker's other tasks waiting.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_slow_settings_file_holds_up_neither_the_figures_nor_the_worker() {
        for loaded in [false, true] {
            let n = Node::new();
            if loaded {
                lock(&n.budget.inner).settings = Some(StorageSettings::default());
            }
            let budget = Arc::new(n.budget);
            let elsewhere = tempfile::tempdir().unwrap();
            let (held, is_held) = mpsc::channel();
            let (release, released) = mpsc::channel::<()>();
            let slow = std::thread::spawn(move || {
                // the change runs under the lock of every read and write of a settings file
                settings::update(elsewhere.path(), |_| {
                    held.send(()).unwrap();
                    let _ = released.recv_timeout(Duration::from_secs(60));
                    Ok::<_, UpdateError<()>>(())
                })
                .map(|_| ())
                .unwrap();
            });
            is_held.recv().unwrap();
            let b = Arc::clone(&budget);
            let pass = tokio::spawn(async move {
                ROOT_DISK.set(Some(disk(10 * GIB, 100 * GIB)));
                b.refresh(None);
            });
            // waits here block this thread, which is not the worker
            let (within, begun) = (Duration::from_secs(10), Instant::now());
            while budget.file.try_lock().is_ok() {
                assert!(begun.elapsed() < within, "it goes to the file");
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(20));
            let (ran, other) = mpsc::channel();
            tokio::spawn(async move { ran.send(()) });
            let other = other.recv_timeout(within);
            let (b, (done, figures)) = (Arc::clone(&budget), mpsc::channel());
            std::thread::spawn(move || done.send(b.figures().keep));
            let figures = figures.recv_timeout(within);
            assert!(!pass.is_finished(), "the file was held all along");
            release.send(()).unwrap();
            assert!(other.is_ok(), "the worker went on");
            assert_eq!(figures.unwrap().is_some(), loaded, "the figures too");
            pass.await.unwrap();
            slow.join().unwrap();
            assert!(file(&n.dir.path().join("state")).contains("1610612736"));
        }
    }

    #[test]
    fn a_new_budget_has_the_disks_default_and_the_rings_know_the_logs() {
        let n = Node::new();
        let at = layout(n.dir.path());
        let log = paths::agent_log(&at);
        std::fs::create_dir(log.parent().unwrap()).unwrap();
        std::fs::write(&log, b"").unwrap();
        let b = Budget::new(&at, n.budget.service.store(), Some("Hub4A"), &n.fabric);
        b.begin(&at);
        assert!(logs::capped().contains(&log));
        assert!((b.logs)(&b.root).files >= 1);
        let d = disk_of(n.dir.path()).unwrap();
        let stored = settings::load(&n.state()).unwrap().settings.keep_default();
        if !d.below_floor() && !b.termux {
            let near = stored.unwrap().abs_diff(default_keep(false, true, d));
            assert!(near < GIB, "a hub's figure, on this disk: {near}");
        }
    }

    /// The only test that sets [`CURRENT`]. Other tests' passes run this budget too meanwhile, so it
    /// asserts nothing one of them could undo, and no failure leaves the budget behind.
    #[test]
    fn the_daemons_start_makes_the_budget_the_pass_runs() {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                *lock(&CURRENT) = None;
            }
        }
        let n = Node::new();
        let _clear = Clear;
        let store = n.budget.service.store();
        let b = start(&layout(n.dir.path()), store, Some("Hub4A"), &n.fabric);
        assert!(Arc::ptr_eq(&b, &current().unwrap()) && b.hub_category);
        assert!(lock(&b.inner).settings.is_some(), "it began");
        on_pass(&PassCtx {
            fabric_live_bytes: Some(42),
            ..PassCtx::default()
        });
        assert!(lock(&b.inner).fabric.is_some());
    }
}
