//! Layer 8 (`os/8-storage/README.md` §4.4 `agent`, §4.3 step 4, §2.6 `agent/work/`, §3 J9; row
//! D11): the `agent` class's reclaimer.
//!
//! **The order** (§4.4), each group oldest `seq` first ("oldest" is `seq` distance; no clock):
//! 1. finished tasks with no undecided proposal, each with its record, its `agent/work/<task>/` (an
//!    opencode working tree) and its decided proposal and decision when it has them;
//! 2. decided proposals with no task, with their decision;
//! 3. whole conversations, the head and its stream.
//!
//! **Never** an undecided proposal, a running task, a `pending` decision or the conversation of a
//! turn in flight: the states are declared to J9 ([`start`]), whose guard refuses them whatever a
//! reclaimer asks, and the order above never asks for them. What only one of the two sides knows
//! keeps a record too: a task some undecided proposal names, in the store or still in the spool (an
//! agent that died between the two writes leaves such a pair, and its task may be taken first), a
//! task or a proposal whose spool file still stands (the next sweep would bring it back, a decided
//! proposal as an open one), a record whose names do not parse. A decision with no proposal in the
//! store is left: its proposal may still stand in the spool.
//!
//! **The class's export offer** (§4.5) is the caller's: the budget (row D10) asks for a reclaim only
//! once it is answered. It asks through [`reclaim`], J9's call and then the trees' removal.
//!
//! **A long conversation** (over [`RECLAIM_STEP`]) goes from its oldest message over the reclaim's
//! steps, so a step's WAL stays near a step; one that ends inside it leaves its newest messages under
//! the head's unchanged `seq`, first in the next reclaim. A shorter one goes whole or not at all.
//!
//! **A tree and its record go together** (§2.6). In the step's transaction, before the record is
//! deleted, the tree is renamed to `agent/work/.reclaim/<task>` ([`TRASH`]; no id starts with a
//! dot) and both directories are synced; it is emptied only once that transaction is committed and
//! checkpointed ([`reclaim`], outside the store's lock). A crash between any two of those steps is
//! told by the record: still there, the tree is put back; gone, the tree is removed ([`start`], at
//! the daemon's start, and after every reclaim). It is looked for and its tree put back under the
//! store's lock, so no reclaim deletes it in between.
//!
//! **When the trees are out of reach** (`agent/work/` a link, a trash that cannot be made on a full
//! disk) the tasks that have one stay and the rest goes. A file or a link in the trash's place is
//! unlinked: the name is the reclaim's own.
//!
//! **What a third-party program wrote** is never trusted: `agent/work/` and everything below it is
//! reached through open descriptors, no link is followed (a link is itself unlinked), and nothing
//! outside `agent/work/` is named. A tree is emptied flat, each directory in it moved up into the
//! trash before it is read, so its depth costs neither stack nor descriptors.
//!
//! **Never adds** (§1 rule 2): a walk beyond the `agent/work/<task>/` it deletes, a timer. The spool's
//! proposals are one `readdir` of a flat directory, empty but for what no sweep could take, in a step
//! that has a finished task to delete, at most [`SPOOL_READ`]. A start that finds the trash not empty
//! runs its one removal on a thread of its own.

use crate::daemon::state::legacy::{FINISHED, RUNNING, TASKS_NS, UNDECIDED};
use crate::daemon::state::schema::ROW_OVERHEAD;
use crate::daemon::state::service::{
    stream_of, valid_id, Class, Protected, Reclaim, Reclaimed, Reclaimer, Record, ServiceError,
    StateService, DECIDED, DECISIONS_NS, MAX_BODY, PENDING, PROPOSALS_NS, RECLAIM_STEP,
};
use crate::daemon::state::{NodeState, StateError};
use rusqlite::params;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

/// The conversations' namespace (§2.2 rule 5).
const CONVERSATIONS_NS: &str = crate::daemon::dashboard::api_v1::relay::CONVERSATIONS_NS;
/// Where a tree waits under `agent/work/` from its record's delete to its removal.
const TRASH: &str = ".reclaim";
/// The most a step reads of the spool's proposals, each entry at least [`SPOOL_ENTRY`] of it.
const SPOOL_READ: u64 = 8 << 20;
const SPOOL_ENTRY: u64 = 4096;
/// Records read at a time.
const PAGE: usize = 64;
/// How often a directory something still writes into is emptied again before it is left.
const ROUNDS: usize = 8;

/// The `agent` class's reclaimer (§4.4), registered with J9 for `agent/*` by [`start`].
#[derive(Debug)]
pub struct AgentReclaimer {
    root: PathBuf,
    /// The log says that a tree could not be moved (one line a run).
    told: AtomicBool,
}

/// At daemon start (from `state::start`, before any reclaim): the states of `agent/*` a reclaim
/// never touches declared and the reclaimer registered (§3 J9), then what a crash left in the trash
/// settled, on a thread of its own when there is anything (else no thread and no store open).
pub fn start(store: &Arc<NodeState>) -> Option<JoinHandle<()>> {
    let svc = StateService::of(Arc::clone(store));
    if let Err(e) = register(&svc) {
        log(&format!("the agent reclaimer is not registered: {e}"));
    }
    let waiting = matches!(trash_names(root_of(&svc)), Ok(names) if !names.is_empty());
    let settle = move || settle(&svc);
    if !waiting {
        return None;
    }
    std::thread::Builder::new()
        .name("111-reclaim".into())
        .spawn(settle)
        .map_err(|e| log(&format!("agent/work/{TRASH} waits for the next start: {e}")))
        .ok()
}

fn register(svc: &StateService) -> Result<(), ServiceError> {
    let states = |s: &[&str]| Protected::States(s.iter().map(|s| (*s).to_string()).collect());
    svc.declare(PROPOSALS_NS, states(&[UNDECIDED]))?;
    svc.declare(TASKS_NS, states(&[RUNNING]))?;
    svc.declare(DECISIONS_NS, states(&[PENDING]))?;
    svc.declare(CONVERSATIONS_NS, states(&[]))?;
    svc.register(
        Class::Agent.id(),
        Arc::new(AgentReclaimer {
            root: root_of(svc).to_path_buf(),
            told: AtomicBool::new(false),
        }),
    )
}

/// J9's [`reclaim`](StateService::reclaim), then the removal of the trees whose tasks it deleted: the
/// call the budget (§4.3 step 4, row D10) makes. Blocking, and as long as the trees are large; the
/// trees go outside the store's lock, whatever the reclaim answered. Their bytes are in no figure
/// (§4.1: `agent/work/` is not budgeted).
pub fn reclaim(svc: &StateService, class: Class, bytes: u64) -> Result<Reclaimed, ServiceError> {
    let out = svc.reclaim(class, bytes);
    if class == Class::Agent {
        settle(svc);
    }
    out
}

impl Reclaimer for AgentReclaimer {
    fn reclaim(&self, r: &mut Reclaim<'_>) -> Result<(), ServiceError> {
        self.finished_tasks(r)?;
        self.lone_proposals(r)?;
        conversations(r)
    }
}

impl AgentReclaimer {
    /// §4.4's first group. A tree that cannot be moved keeps its task; a rename not yet synced ends
    /// the step, whose transaction then rolls back.
    fn finished_tasks(&self, r: &mut Reclaim<'_>) -> Result<(), ServiceError> {
        let mut trees = Trees::new(self);
        let mut awaited = None;
        let mut after = None;
        while !r.done() {
            let page = r.list(TASKS_NS, None, after, PAGE)?;
            for task in &page.items {
                if r.done() {
                    break;
                }
                let Some(proposal) = self.going(r, task, &mut awaited)? else {
                    continue;
                };
                if !trees.take(&task.id)? {
                    continue;
                }
                let gone = r.remove(TASKS_NS, &task.id)?
                    && match &proposal {
                        Some(id) => r.remove(PROPOSALS_NS, id)?,
                        None => true,
                    };
                if !gone {
                    return Err(ServiceError::Invalid("a record in use was asked for"));
                }
            }
            after = page.next_after_seq;
            if after.is_none() {
                break;
            }
        }
        trees.sync()
    }

    /// Whether `task` may go, and with which proposal: `None` when it stays. `awaited`: read at the
    /// first use in a step.
    fn going(
        &self,
        r: &Reclaim<'_>,
        task: &Record,
        awaited: &mut Option<Awaited>,
    ) -> Result<Option<Option<String>>, ServiceError> {
        if !FINISHED.contains(&task.state.as_str())
            || r.is_in_use(TASKS_NS, &task.id)
            || self.stands(TASKS_NS, &task.id)
        {
            return Ok(None);
        }
        let Some(names) = Names::of(&task.body) else {
            return Ok(None);
        };
        let (names_one, mut with) = (names.proposal_id.is_some(), None);
        if let Some(id) = names.proposal_id {
            if self.stands(PROPOSALS_NS, &id) || r.is_in_use(PROPOSALS_NS, &id) {
                return Ok(None);
            }
            if let Some(p) = r.get(PROPOSALS_NS, &id)? {
                let decision = r.get(DECISIONS_NS, &id)?;
                if p.state != DECIDED
                    || decision.is_some_and(|d| r.is_protected(DECISIONS_NS, &d.state))
                {
                    return Ok(None);
                }
                with = Some(id);
            }
        }
        let awaited = match awaited {
            Some(known) => known,
            None => awaited.insert(Awaited::read(r, &self.root)?),
        };
        let kept = awaited.tasks.contains(&task.id) || !(names_one || awaited.whole);
        Ok((!kept).then_some(with))
    }

    /// §4.4's second group: a decided proposal whose task is neither in the store nor in the spool.
    /// [`Reclaim::remove`] takes its decision and leaves both while that one is `pending`.
    fn lone_proposals(&self, r: &mut Reclaim<'_>) -> Result<(), ServiceError> {
        let mut after = None;
        while !r.done() {
            let page = r.list(PROPOSALS_NS, Some(DECIDED), after, PAGE)?;
            for p in &page.items {
                if r.done() {
                    break;
                }
                let Some(names) = Names::of(&p.body) else {
                    continue;
                };
                let has_task = match &names.task_id {
                    Some(id) => self.stands(TASKS_NS, id) || r.get(TASKS_NS, id)?.is_some(),
                    None => false,
                };
                if !has_task && !self.stands(PROPOSALS_NS, &p.id) {
                    r.remove(PROPOSALS_NS, &p.id)?;
                }
            }
            after = page.next_after_seq;
            if after.is_none() {
                break;
            }
        }
        Ok(())
    }

    /// Whether the spool file of (`ns`, `id`) stands (one `lstat`; an error reads as standing).
    fn stands(&self, ns: &str, id: &str) -> bool {
        let file = self.root.join(ns).join(format!("{id}.json"));
        !matches!(fs::symlink_metadata(file), Err(e) if e.kind() == ErrorKind::NotFound)
    }
}

/// §4.4's third group: whole conversations by their head's `seq`; one longer than a step from its
/// oldest message (the module's words).
fn conversations(r: &mut Reclaim<'_>) -> Result<(), ServiceError> {
    let mut after = None;
    while !r.done() {
        let page = r.list(CONVERSATIONS_NS, None, after, PAGE)?;
        for head in &page.items {
            if r.done() {
                break;
            }
            if r.is_in_use(CONVERSATIONS_NS, &head.id) {
                continue;
            }
            let stream = stream_of(CONVERSATIONS_NS, &head.id);
            match long(r, &stream)? {
                Some(through) => {
                    r.trim(&stream, through)?;
                }
                None => {
                    r.remove(CONVERSATIONS_NS, &head.id)?;
                }
            }
        }
        after = page.next_after_seq;
        if after.is_none() {
            break;
        }
    }
    Ok(())
}

/// `None` when `stream` is at most a step long; else the `seq` through which its oldest entries
/// make up what this step still asks for. Reads one page past a step of it at most.
fn long(r: &Reclaim<'_>, stream: &str) -> Result<Option<i64>, ServiceError> {
    let (mut sum, mut through, mut after) = (0u64, None, None);
    loop {
        let page = r.read_stream(stream, after, PAGE)?;
        for e in &page.items {
            sum = sum
                .saturating_add(u64::try_from(e.body.len()).unwrap_or(u64::MAX))
                .saturating_add(ROW_OVERHEAD);
            if sum >= r.left() {
                through = through.or(Some(e.seq));
            }
            if sum > RECLAIM_STEP {
                return Ok(through);
            }
        }
        after = page.next_after_seq;
        if after.is_none() {
            return Ok(None);
        }
    }
}

/// The tasks the undecided proposals name.
struct Awaited {
    tasks: BTreeSet<String>,
    /// The spool's proposals were all read; else a task that names none may be one of theirs.
    whole: bool,
}

impl Awaited {
    /// Of the store and of the spool. A step holds the store's lock, so a proposal is in one of them
    /// (its file goes after its record's commit), and the agent writes it before its task ends.
    fn read(r: &Reclaim<'_>, root: &Path) -> Result<Awaited, ServiceError> {
        let mut tasks = BTreeSet::new();
        let mut after = None;
        loop {
            let page = r.list(PROPOSALS_NS, Some(UNDECIDED), after, PAGE)?;
            tasks.extend(
                page.items
                    .iter()
                    .filter_map(|p| Names::of(&p.body)?.task_id),
            );
            after = page.next_after_seq;
            if after.is_none() {
                break;
            }
        }
        let whole = match spooled_tasks(root, &mut tasks) {
            Err(e) if passing(&e) => {
                log(&format!("agent/proposals: {e}"));
                return Err(ServiceError::Invalid("agent/proposals did not open"));
            }
            read => read.unwrap_or(false),
        };
        Ok(Awaited { tasks, whole })
    }
}

/// Add the tasks the proposals in the spool name; whether each was read, within [`SPOOL_READ`]. What
/// no release takes for a proposal (a link, over [`MAX_BODY`], not JSON) names none.
fn spooled_tasks(root: &Path, tasks: &mut BTreeSet<String>) -> io::Result<bool> {
    #[cfg(test)]
    tests::fails("spool")?;
    let Some(spool) = open_under(root, &["agent", "proposals"])? else {
        return Ok(true);
    };
    let mut left = SPOOL_READ;
    for entry in fs::read_dir(spool.path())? {
        let entry = entry?;
        let name = entry.file_name();
        let id = name.to_str().and_then(|n| n.strip_suffix(".json"));
        let mut cost = SPOOL_ENTRY;
        if id.is_some_and(valid_id) && entry.file_type()?.is_file() {
            let open = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(entry.path());
            if let Some(file) = absent(open)? {
                let meta = file.metadata()?;
                if meta.is_file() && meta.len() <= MAX_BODY as u64 {
                    cost = cost.max(meta.len());
                    let mut body = Vec::new();
                    file.take(MAX_BODY as u64).read_to_end(&mut body)?;
                    tasks.extend(Names::of(&body).and_then(|n| n.task_id));
                }
            }
        }
        match left.checked_sub(cost) {
            Some(rest) => left = rest,
            None => return Ok(false),
        }
    }
    Ok(true)
}

/// The ids a task's or a proposal's record names, as the agent wrote them (`A/src/store.rs`).
#[derive(Deserialize)]
struct Names {
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    proposal_id: Option<String>,
}

impl Names {
    /// `None` for a body that is no such object; a name that is no id is none.
    fn of(body: &[u8]) -> Option<Names> {
        let n: Names = serde_json::from_slice(body).ok()?;
        Some(Names {
            task_id: n.task_id.filter(|id| valid_id(id)),
            proposal_id: n.proposal_id.filter(|id| valid_id(id)),
        })
    }
}

// ---- the trees under agent/work/ (§2.6) ----

/// A directory held open. A name in it is reached through its descriptor
/// (`/proc/self/fd/<n>/<name>`), so nothing renamed or linked over the way to it moves an operation
/// elsewhere.
pub(super) struct Dir(File);

impl Dir {
    /// Open the directory at `path`, its last component never a link.
    pub(super) fn open(path: &Path) -> io::Result<Dir> {
        let dir = Dir(OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?);
        // without /proc no name in it would be found: never read as an empty directory
        fs::metadata(dir.path()).map_err(|e| io::Error::other(format!("/proc/self/fd: {e}")))?;
        Ok(dir)
    }

    pub(super) fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }

    pub(super) fn at(&self, name: impl AsRef<OsStr>) -> PathBuf {
        self.path().join(name.as_ref())
    }

    fn names(&self) -> io::Result<Vec<OsString>> {
        fs::read_dir(self.path())?
            .map(|e| e.map(|e| e.file_name()))
            .collect()
    }
}

/// `agent/work/` under the node root; `None` when there is none.
fn open_work(root: &Path) -> io::Result<Option<Dir>> {
    open_under(root, &["agent", "work"])
}

/// The directory `names` below `root`, none of them a link; `None` when one is not there.
pub(super) fn open_under(root: &Path, names: &[&str]) -> io::Result<Option<Dir>> {
    let (mut at, mut dir) = (root.to_path_buf(), None);
    for name in names {
        let Some(next) = absent(Dir::open(&at.join(name)))? else {
            return Ok(None);
        };
        at = next.path();
        dir = Some(next);
    }
    Ok(dir)
}

/// `None` for what is not there.
fn absent<T>(res: io::Result<T>) -> io::Result<Option<T>> {
    match res {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The trash of `work`; `None` when there is none, or something else in its place.
fn open_trash(work: &Dir) -> io::Result<Option<Dir>> {
    let at = work.at(TRASH);
    match absent(ours(&at).and_then(|()| Dir::open(&at))) {
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => Ok(None),
        res => res,
    }
}

/// The trash of `work`, made when there is none; a file or a link in its place is unlinked first.
fn make_trash(work: &Dir) -> io::Result<Dir> {
    #[cfg(test)]
    tests::fails("trash")?;
    let at = work.at(TRASH);
    if absent(fs::symlink_metadata(&at))?.is_some_and(|m| !m.is_dir()) {
        absent(fs::remove_file(&at))?;
    }
    match DirBuilder::new().mode(0o700).create(&at) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    open_trash(work)?.ok_or_else(|| io::Error::other("not a directory"))
}

/// Whether the process was short of something just then, which says nothing of what it opened.
fn passing(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EMFILE | libc::ENFILE | libc::ENOMEM)
    )
}

/// The names in the trash.
fn trash_names(root: &Path) -> io::Result<Vec<OsString>> {
    match open_work(root)? {
        Some(work) => open_trash(&work)?.map_or(Ok(Vec::new()), |trash| trash.names()),
        None => Ok(Vec::new()),
    }
}

/// The trees one step moves to the trash, `agent/work/` opened at the first one.
struct Trees<'a> {
    by: &'a AgentReclaimer,
    at: Option<Place>,
    moved: bool,
}

/// `agent/work/` as a step found it.
enum Place {
    /// None: no task has a tree.
    Absent,
    /// A link, no directory, or one that does not open: whether a task has a tree is not known, so
    /// every task stays.
    Refused(io::Error),
    /// The directory, with no trash to move a tree to: a task that has one stays.
    NoTrash(Dir, io::Error),
    /// The directory and its trash.
    Open(Dir, Dir),
}

impl<'a> Trees<'a> {
    fn new(by: &'a AgentReclaimer) -> Trees<'a> {
        Trees {
            by,
            at: None,
            moved: false,
        }
    }

    /// Move `task`'s tree to the trash. `Ok(false)`: it could not be, and its task stays. An error
    /// ends the reclaim: a [`passing`] one, after which the next reclaim keeps the order.
    fn take(&mut self, task: &str) -> Result<bool, ServiceError> {
        if self.at.is_none() {
            self.at = Some(match Self::open(&self.by.root) {
                Ok(place) => place,
                Err(e) => {
                    log(&format!("agent/work: {e}"));
                    return Err(ServiceError::Invalid("agent/work did not open"));
                }
            });
        }
        let moved = match &self.at {
            Some(Place::Open(work, trash)) => shift(work, trash, OsStr::new(task)),
            Some(Place::NoTrash(work, e)) => match absent(fs::symlink_metadata(work.at(task))) {
                Ok(None) => Ok(false),
                Ok(Some(_)) => Err(io::Error::other(format!("{TRASH}: {e}"))),
                Err(e) => Err(e),
            },
            Some(Place::Refused(e)) => Err(io::Error::other(format!("agent/work: {e}"))),
            Some(Place::Absent) | None => Ok(false),
        };
        match moved {
            Ok(moved) => {
                self.moved |= moved;
                Ok(true)
            }
            Err(e) => {
                if !self.by.told.swap(true, SeqCst) {
                    log(&format!("agent/work/{task} stays, its task with it: {e}"));
                }
                Ok(false)
            }
        }
    }

    fn open(root: &Path) -> io::Result<Place> {
        let work = match open_work(root) {
            Ok(Some(work)) => work,
            Ok(None) => return Ok(Place::Absent),
            Err(e) if passing(&e) => return Err(e),
            Err(e) => return Ok(Place::Refused(e)),
        };
        match make_trash(&work) {
            Ok(trash) => Ok(Place::Open(work, trash)),
            Err(e) if passing(&e) => Err(e),
            Err(e) => Ok(Place::NoTrash(work, e)),
        }
    }

    /// The renames on disk, before the records' delete commits (the module's words).
    fn sync(&self) -> Result<(), ServiceError> {
        if let (true, Some(Place::Open(work, trash))) = (self.moved, &self.at) {
            if let Err(e) = trash.0.sync_all().and_then(|()| work.0.sync_all()) {
                log(&format!("agent/work: {e}"));
                return Err(ServiceError::Invalid("agent/work was not synced"));
            }
        }
        Ok(())
    }
}

/// Rename `name` from one directory to the other, whatever it is; whether it was there.
fn shift(from: &Dir, to: &Dir, name: &OsStr) -> io::Result<bool> {
    let at = from.at(name);
    let Some(meta) = absent(fs::symlink_metadata(&at))? else {
        return Ok(false);
    };
    if meta.is_dir() {
        ours(&at)?;
    }
    fs::rename(at, to.at(name))?;
    Ok(true)
}

/// Give the directory at `path` its owner's bits (a tree may hold read-only ones, which could be
/// neither emptied nor moved), through a descriptor, so a link in its place is refused.
fn ours(path: &Path) -> io::Result<()> {
    let dir = Dir(OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?);
    if dir.0.metadata()?.permissions().mode() & 0o700 != 0o700 {
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Settle the trash (the module's words): a tree whose task the store still holds goes back, every
/// other thing in it is removed. What cannot be done now waits for the next reclaim or start.
fn settle(svc: &StateService) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Err(e) = try_settle(svc) {
        log(&format!("agent/work/{TRASH}: {e}"));
    }
}

fn try_settle(svc: &StateService) -> anyhow::Result<()> {
    let Some(work) = open_work(root_of(svc))? else {
        return Ok(());
    };
    let Some(trash) = open_trash(&work)? else {
        return Ok(());
    };
    let (mut gone, mut back, mut failed) = (Vec::new(), false, None);
    for name in trash.names()? {
        match put_back(svc, &trash, &work, &name)? {
            None => gone.push(name),
            Some(Ok(())) => back = true,
            Some(Err(e)) => failed = Some(e),
        }
    }
    if back {
        work.0.sync_all()?;
        trash.0.sync_all()?;
    }
    if !gone.is_empty() {
        // the deletes on disk before the trees go: a commit alone may be lost with the power
        settled_wal(svc)?;
        let mut part = 0;
        for name in gone {
            if let Err(e) = remove(&trash, name, &mut part) {
                failed = Some(e);
            }
        }
    }
    failed.map_or(Ok(()), |e| Err(e.into()))
}

/// Put the tree `name` back when the store holds its task: how that went, `None` for one it does not
/// hold. Both under the store's lock: the transaction that moved the tree has ended, and no other
/// deletes the record before its tree is back.
fn put_back(
    svc: &StateService,
    trash: &Dir,
    work: &Dir,
    name: &OsStr,
) -> Result<Option<io::Result<()>>, StateError> {
    let Some(id) = name.to_str().filter(|n| valid_id(n)) else {
        return Ok(None);
    };
    svc.store().read(|c| {
        let held: bool = c
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM records WHERE ns = ?1 AND id = ?2)")?
            .query_row(params![TASKS_NS, id], |r| r.get(0))?;
        #[cfg(test)]
        tests::between();
        Ok(held.then(|| shift(trash, work, name).map(|_| ())))
    })
}

/// Everything committed so far checkpointed, so on disk; an error while a reader keeps it from it.
fn settled_wal(svc: &StateService) -> anyhow::Result<()> {
    let busy: i64 = svc.store().read(|c| -> Result<i64, StateError> {
        Ok(c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?)
    })?;
    anyhow::ensure!(busy == 0, "a reader held the store's WAL");
    Ok(())
}

/// Remove `name` of the trash whole: each directory met is moved up into the trash (`.<n>`, `part`
/// the next n) and emptied in its turn. What could not go stays there; the first error of it.
fn remove(trash: &Dir, name: OsString, part: &mut u64) -> io::Result<()> {
    let mut failed = None;
    let mut parts = Vec::new();
    let mut at = Some(name);
    while let Some(name) = at {
        if let Err(e) = empty(trash, &trash.at(&name), &mut parts, part) {
            failed.get_or_insert(e);
        }
        at = parts.pop().map(|n: u64| format!(".{n}").into());
    }
    failed.map_or(Ok(()), Err)
}

/// Remove `path`, a file, a link or a directory, its own directories moved to the trash first.
fn empty(trash: &Dir, path: &Path, parts: &mut Vec<u64>, part: &mut u64) -> io::Result<()> {
    let Some(meta) = absent(fs::symlink_metadata(path))? else {
        return Ok(());
    };
    if !meta.is_dir() {
        return fs::remove_file(path);
    }
    ours(path)?;
    let mut round = 0;
    loop {
        round += 1;
        let dir = Dir::open(path)?;
        let mut failed = None;
        for entry in fs::read_dir(dir.path())? {
            let entry = entry?;
            let res = if entry.file_type()?.is_dir() {
                move_up(trash, &entry.path(), part).map(|n| parts.push(n))
            } else {
                fs::remove_file(entry.path())
            };
            match res {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    failed.get_or_insert(e);
                }
                _ => {}
            }
        }
        if let Some(e) = failed {
            return Err(e);
        }
        match fs::remove_dir(path) {
            Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty && round < ROUNDS => {}
            res => return res,
        }
    }
}

/// Move the directory at `path` to the trash under the next free `.<n>`: that n.
fn move_up(trash: &Dir, path: &Path, part: &mut u64) -> io::Result<u64> {
    ours(path)?;
    loop {
        let n = *part;
        *part += 1;
        match fs::rename(path, trash.at(format!(".{n}"))) {
            Ok(()) => return Ok(n),
            // a crash left one of that name
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTEMPTY | libc::EEXIST)) => {}
            Err(e) => return Err(e),
        }
    }
}

/// The node root: `node/state.db` is two below it.
fn root_of(svc: &StateService) -> &Path {
    let db = svc.store().path();
    db.ancestors().nth(2).unwrap_or(db)
}

fn log(line: &str) {
    eprintln!("111 storage: {line}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh111::keys::ModeS;
    use serde_json::json;
    use std::cell::{Cell, RefCell};
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;
    use std::time::Duration;
    use zeroize::Zeroizing;

    thread_local! {
        /// What opening the `trash` or the `spool` fails with on this thread.
        static ERROR: Cell<Option<(&str, i32)>> = const { Cell::new(None) };
        /// Run once by [`put_back`], between its look and its move.
        static BETWEEN: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    pub(super) fn fails(what: &str) -> io::Result<()> {
        match ERROR.get() {
            Some((at, e)) if at == what => Err(io::Error::from_raw_os_error(e)),
            _ => Ok(()),
        }
    }

    pub(super) fn between() {
        if let Some(run) = BETWEEN.take() {
            run();
        }
    }

    /// A scratch root with its node-state store, the reclaimer registered as a start does.
    struct Node {
        dir: tempfile::TempDir,
        svc: StateService,
    }

    impl Node {
        fn new() -> Node {
            let dir = tempfile::tempdir().unwrap();
            let keys = ModeS::new(Zeroizing::new([7u8; 32]), [0x5d; 32]);
            let store = Arc::new(NodeState::new(dir.path(), &keys));
            assert!(start(&store).is_none(), "nothing to settle, no thread");
            assert!(!store.is_open(), "a start opens nothing");
            Node {
                dir,
                svc: StateService::of(store),
            }
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn put(&self, ns: &str, id: &str, state: &str, body: &str) {
            self.svc.put(ns, id, state, body.as_bytes()).unwrap();
        }

        /// A task as the spool ingests it, with a work tree a third-party program left.
        fn task(&self, id: &str, state: &str, proposal: Option<&str>) {
            let body = json!({"schema": 1, "id": id, "kind": "patch", "state": state,
                "proposal_id": proposal});
            self.put(TASKS_NS, id, state, &body.to_string());
            self.tree(id);
        }

        fn tree(&self, id: &str) {
            fs::create_dir_all(self.work(id).join("home/.cache/a")).unwrap();
            fs::write(self.work(id).join("home/.cache/a/x"), "x").unwrap();
            fs::write(self.work(id).join("opencode.json"), id).unwrap();
        }

        /// A proposal, and its decision when it is decided.
        fn proposal(&self, id: &str, state: &str, task: Option<&str>) {
            let body = json!({"schema": 1, "id": id, "task_id": task, "kind": "patch",
                "title": "t", "body": "b"});
            self.put(PROPOSALS_NS, id, state, &body.to_string());
            if state == DECIDED {
                self.begin(id);
                self.svc.decision_complete(id, None).unwrap();
            }
        }

        fn begin(&self, id: &str) {
            let d = json!({"schema": 1, "decision": "accept", "at": "x"});
            self.svc.decision_begin(id, &d).unwrap();
        }

        /// A conversation of `n` messages of `len` bytes.
        fn talk(&self, id: &str, n: usize, len: usize) {
            self.put(CONVERSATIONS_NS, id, "chat", "{}");
            for _ in 0..n {
                self.svc
                    .append(&stream_of(CONVERSATIONS_NS, id), &vec![b'm'; len])
                    .unwrap();
            }
        }

        fn messages(&self, id: &str) -> usize {
            let stream = stream_of(CONVERSATIONS_NS, id);
            self.svc
                .read_stream(&stream, None, 1000)
                .unwrap()
                .items
                .len()
        }

        fn work(&self, name: &str) -> PathBuf {
            self.root().join("agent/work").join(name)
        }

        fn spool(&self, ns: &str, id: &str) -> PathBuf {
            let dir = self.root().join(ns);
            fs::create_dir_all(&dir).unwrap();
            let file = dir.join(format!("{id}.json"));
            fs::write(&file, "{}").unwrap();
            file
        }

        fn has(&self, ns: &str, id: &str) -> bool {
            self.svc.get(ns, id).unwrap().is_some()
        }

        /// Everything the class holds, `<namespace's last name>/<id>`, oldest `seq` first.
        fn held(&self) -> Vec<String> {
            let mut all = Vec::new();
            for ns in [TASKS_NS, PROPOSALS_NS, DECISIONS_NS, CONVERSATIONS_NS] {
                for r in self.svc.list(ns, None, None, 1000).unwrap().items {
                    all.push((r.seq, format!("{}/{}", &ns["agent/".len()..], r.id)));
                }
            }
            all.sort();
            all.into_iter().map(|(_, name)| name).collect()
        }

        /// One reclaim of the least a reclaim can take: what went.
        fn next(&self) -> Vec<String> {
            let before = self.held();
            reclaim(&self.svc, Class::Agent, 1).unwrap();
            let after = self.held();
            before.into_iter().filter(|r| !after.contains(r)).collect()
        }

        fn all(&self) -> Reclaimed {
            let r = reclaim(&self.svc, Class::Agent, u64::MAX).unwrap();
            assert_eq!(self.trash(), Vec::<OsString>::new());
            r
        }

        fn trash(&self) -> Vec<OsString> {
            trash_names(self.root()).unwrap()
        }

        /// Things of every kind that may go, older and newer than what a test keeps.
        fn around(&self, tag: &str) {
            self.talk(&format!("c-{tag}"), 2, 10);
            self.proposal(&format!("p-lone-{tag}"), DECIDED, None);
            self.proposal(
                &format!("p-{tag}"),
                DECIDED,
                Some(format!("t-{tag}").as_str()),
            );
            self.task(
                &format!("t-{tag}"),
                "done",
                Some(format!("p-{tag}").as_str()),
            );
            self.task(&format!("t-failed-{tag}"), "failed", None);
        }
    }

    #[test]
    fn finished_tasks_go_first_then_lone_decided_proposals_then_conversations_oldest_seq_first() {
        let n = Node::new();
        n.talk("c-old", 3, 10);
        n.proposal("p-lone-old", DECIDED, None);
        n.talk("c-new", 1, 10);
        n.proposal("p-lone-new", DECIDED, Some("t-long-gone"));
        n.proposal("p-2", DECIDED, Some("t-2"));
        n.task("t-1", "failed", None);
        n.proposal("p-3", DECIDED, Some("t-3"));
        n.task("t-3", "done", Some("p-3"));
        n.task("t-2", "done", Some("p-2"));
        n.task("t-4", "refused", None);
        // a head written again is the newest: `seq` is the only order
        n.put(CONVERSATIONS_NS, "c-old", "chat", "{}");
        assert_eq!(n.next(), ["tasks/t-1"]);
        assert!(!n.work("t-1").exists());
        assert_eq!(n.next(), ["proposals/p-3", "decisions/p-3", "tasks/t-3"]);
        assert!(!n.work("t-3").exists() && n.work("t-2").exists());
        assert_eq!(n.next(), ["proposals/p-2", "decisions/p-2", "tasks/t-2"]);
        assert_eq!(n.next(), ["tasks/t-4"]);
        assert_eq!(n.next(), ["proposals/p-lone-old", "decisions/p-lone-old"]);
        assert_eq!(n.next(), ["proposals/p-lone-new", "decisions/p-lone-new"]);
        assert_eq!(n.next(), ["conversations/c-new"]);
        assert_eq!(n.messages("c-new"), 0);
        assert_eq!(n.next(), ["conversations/c-old"]);
        assert_eq!(n.svc.usage_of(Class::Agent).unwrap().rows, 0);
        assert_eq!(fs::read_dir(n.work("")).unwrap().count(), 1, "the trash");
        assert!(n.trash().is_empty());
    }

    #[test]
    fn an_undecided_proposal_and_its_task_survive_when_everything_around_them_goes() {
        let n = Node::new();
        n.around("before");
        n.proposal("p-kept", UNDECIDED, Some("t-kept"));
        n.task("t-kept", "done", Some("p-kept"));
        // the agent died between the proposal and the task's end: only the proposal names the pair
        n.proposal("p-orphan", UNDECIDED, Some("t-orphan"));
        n.task("t-orphan", "failed", None);
        // and only the task does
        n.proposal("p-named", UNDECIDED, None);
        n.task("t-named", "done", Some("p-named"));
        n.around("after");
        n.all();
        assert_eq!(
            n.held(),
            [
                "proposals/p-kept",
                "tasks/t-kept",
                "proposals/p-orphan",
                "tasks/t-orphan",
                "proposals/p-named",
                "tasks/t-named"
            ]
        );
        for t in ["t-kept", "t-orphan", "t-named"] {
            assert_eq!(
                fs::read_to_string(n.work(t).join("opencode.json")).unwrap(),
                t
            );
        }
        assert!(!n.work("t-before").exists() && !n.work("t-failed-after").exists());
    }

    #[test]
    fn a_proposal_still_in_the_spool_keeps_its_task_and_tree_when_everything_around_them_goes() {
        let n = Node::new();
        n.around("before");
        // the agent died between the two writes, and the task was taken before the proposal
        n.task("t-orphan", "failed", None);
        let file = n.spool(PROPOSALS_NS, "p-orphan");
        fs::write(&file, r#"{"id":"p-orphan","task_id":"t-orphan"}"#).unwrap();
        // what no release takes for a proposal keeps nothing
        n.task("t-free", "failed", None);
        let named = r#"{"task_id":"t-free"}"#;
        fs::write(n.spool(PROPOSALS_NS, "p-words"), "not json").unwrap();
        fs::write(n.root().join("agent/proposals/.tmp-p.json"), named).unwrap();
        fs::write(n.root().join("aside"), named).unwrap();
        symlink("../../aside", n.root().join("agent/proposals/p-link.json")).unwrap();
        let large = format!("{named}{}", " ".repeat(MAX_BODY));
        fs::write(n.spool(PROPOSALS_NS, "p-large"), large).unwrap();
        n.around("after");
        n.all();
        assert_eq!(n.held(), ["tasks/t-orphan"]);
        assert!(n.work("t-orphan/home/.cache/a/x").exists());
        assert!(!n.work("t-free").exists());
        fs::remove_file(file).unwrap();
        assert_eq!(n.next(), ["tasks/t-orphan"]);
    }

    #[test]
    fn a_spool_not_read_whole_keeps_the_tasks_that_name_no_proposal() {
        let n = Node::new();
        let spool = n.root().join("agent/proposals");
        let kept = |what: &str| {
            n.proposal("p-1", DECIDED, Some("t-1"));
            n.task("t-1", "done", Some("p-1"));
            n.talk("c-1", 1, 10);
            n.all();
            assert_eq!(n.held(), ["tasks/t-lost"], "{what}");
            assert!(n.work("t-lost/opencode.json").exists());
        };
        n.task("t-lost", "failed", None);
        let out = tempfile::tempdir().unwrap();
        symlink(out.path(), &spool).unwrap();
        kept("a link");
        fs::remove_file(&spool).unwrap();
        // more than a step reads
        for i in 0..=SPOOL_READ / MAX_BODY as u64 {
            let file = File::create(n.spool(PROPOSALS_NS, &format!("p-big-{i}"))).unwrap();
            file.set_len(MAX_BODY as u64).unwrap();
        }
        kept("a spool over the bound");
        fs::remove_file(spool.join("p-big-0.json")).unwrap();
        n.all();
        assert_eq!(n.held(), Vec::<String>::new());
    }

    #[test]
    fn a_running_task_survives_when_everything_around_it_goes() {
        let n = Node::new();
        n.around("before");
        n.task("t-running", RUNNING, None);
        // as the agent keeps one: in the spool, its proposal already written and decided
        let file = n.spool(TASKS_NS, "t-spooled");
        n.tree("t-spooled");
        n.proposal("p-spooled", DECIDED, Some("t-spooled"));
        n.around("after");
        n.all();
        assert_eq!(
            n.held(),
            [
                "tasks/t-running",
                "proposals/p-spooled",
                "decisions/p-spooled"
            ]
        );
        assert!(file.exists());
        for t in ["t-running", "t-spooled"] {
            assert!(n.work(t).join("home/.cache/a/x").exists());
        }
    }

    #[test]
    fn a_pending_decision_survives_with_its_proposal_and_task_when_everything_around_it_goes() {
        let n = Node::new();
        n.around("before");
        // a crash between the action and its record leaves this pair, whatever the state says
        n.proposal("p-pending", UNDECIDED, Some("t-pending"));
        n.begin("p-pending");
        n.svc.set_state(PROPOSALS_NS, "p-pending", DECIDED).unwrap();
        n.task("t-pending", "done", Some("p-pending"));
        n.proposal("p-lone", UNDECIDED, None);
        n.begin("p-lone");
        n.svc.set_state(PROPOSALS_NS, "p-lone", DECIDED).unwrap();
        n.around("after");
        n.all();
        assert_eq!(
            n.held(),
            [
                "decisions/p-pending",
                "proposals/p-pending",
                "tasks/t-pending",
                "decisions/p-lone",
                "proposals/p-lone"
            ]
        );
        assert!(n.work("t-pending").exists());
        let d = n.svc.get(DECISIONS_NS, "p-pending").unwrap().unwrap();
        assert_eq!(d.state, PENDING);
    }

    #[test]
    fn the_conversation_of_a_turn_in_flight_survives_when_everything_around_it_goes() {
        let n = Node::new();
        n.around("before");
        n.talk("c-live", 3, 600_000);
        n.around("after");
        let turn = n.svc.in_use(CONVERSATIONS_NS, "c-live").unwrap();
        n.all();
        assert_eq!(n.held(), ["conversations/c-live"]);
        assert_eq!(n.messages("c-live"), 3, "and is not trimmed");
        drop(turn);
        n.all();
        assert_eq!(n.svc.usage_of(Class::Agent).unwrap().rows, 0);
    }

    #[test]
    fn a_record_whose_spool_file_still_stands_stays() {
        let n = Node::new();
        n.proposal("p-1", DECIDED, Some("t-1"));
        n.task("t-1", "done", Some("p-1"));
        n.proposal("p-2", DECIDED, None);
        n.task("t-3", "failed", None);
        // a proposal's file the sweep has not taken: undecided, whatever its task says
        n.task("t-4", "done", Some("p-4"));
        let files = [
            n.spool(PROPOSALS_NS, "p-1"),
            n.spool(PROPOSALS_NS, "p-2"),
            n.spool(TASKS_NS, "t-3"),
            n.spool(PROPOSALS_NS, "p-4"),
        ];
        let held = n.held();
        assert_eq!(n.all().rows, 0);
        assert_eq!(n.held(), held);
        for f in files {
            fs::remove_file(f).unwrap();
        }
        n.all();
        assert_eq!(n.held(), Vec::<String>::new());
    }

    #[test]
    fn a_record_this_release_cannot_read_stays() {
        let n = Node::new();
        n.put(TASKS_NS, "t-words", "done", "not json");
        n.put(TASKS_NS, "t-newer", "paused", r#"{"proposal_id":null}"#);
        n.put(PROPOSALS_NS, "p-words", DECIDED, r#"{"task_id":7}"#);
        n.put(PROPOSALS_NS, "p-newer", "shelved", r#"{"task_id":null}"#);
        // a decision alone: its proposal may still wait in the spool
        n.begin("d-alone");
        n.svc.decision_complete("d-alone", None).unwrap();
        assert_eq!(n.all().rows, 0);
        assert_eq!(n.held().len(), 5);
    }

    #[test]
    fn a_conversation_goes_whole_and_a_long_one_from_its_oldest_message_over_the_steps() {
        let n = Node::new();
        n.talk("c-short", 3, 1000);
        n.talk("c-long", 5, 500_000);
        n.talk("c-last", 1, 10);
        let first = |id: &str| {
            let stream = stream_of(CONVERSATIONS_NS, id);
            n.svc.read_stream(&stream, None, 1).unwrap().items[0].seq
        };
        assert_eq!(n.next(), ["conversations/c-short"], "whole, for one byte");
        // longer than a step: what was asked for, from the oldest
        let oldest = first("c-long");
        assert!(n.next().is_empty());
        assert_eq!((n.messages("c-long"), first("c-long")), (4, oldest + 1));
        assert!(n.next().is_empty());
        assert_eq!(n.messages("c-long"), 3);
        assert!(n.next().is_empty());
        // now a step holds it
        assert_eq!(n.next(), ["conversations/c-long"]);
        assert_eq!(n.messages("c-long"), 0);
        assert_eq!(n.held(), ["conversations/c-last"]);
        // over one reclaim: whole, each step's WAL near a step (the turns' own put away first)
        n.talk("c-long", 20, 500_000);
        settled_wal(&n.svc).unwrap();
        let r = reclaim(&n.svc, Class::Agent, 10_000_000).unwrap();
        assert_eq!(n.held(), Vec::<String>::new());
        assert!(r.wal_bytes < 3 * RECLAIM_STEP, "{}", r.wal_bytes);
    }

    /// The reclaimer, then a failure: the step's transaction rolls back.
    struct Cut(AgentReclaimer);

    impl Reclaimer for Cut {
        fn reclaim(&self, r: &mut Reclaim<'_>) -> Result<(), ServiceError> {
            self.0.reclaim(r)?;
            Err(ServiceError::Invalid("cut"))
        }
    }

    #[test]
    fn a_crash_before_the_delete_commits_puts_the_tree_back() {
        let n = Node::new();
        n.proposal("p-1", DECIDED, Some("t-1"));
        n.task("t-1", "done", Some("p-1"));
        let cut = Cut(AgentReclaimer {
            root: n.root().to_path_buf(),
            told: AtomicBool::new(false),
        });
        n.svc.register("agent", Arc::new(cut)).unwrap();
        // J9's call alone: the process ends before anything is settled
        assert!(n.svc.reclaim(Class::Agent, u64::MAX).is_err());
        assert!(n.has(TASKS_NS, "t-1") && n.has(PROPOSALS_NS, "p-1"));
        assert_eq!(n.trash(), ["t-1"], "the tree waits, whole");
        // the next start
        start(n.svc.store()).unwrap().join().unwrap();
        assert!(n.work("t-1/home/.cache/a/x").exists());
        assert!(n.trash().is_empty());
        // and what a failed reclaim moved is put back at once too
        let cut = Cut(AgentReclaimer {
            root: n.root().to_path_buf(),
            told: AtomicBool::new(false),
        });
        n.svc.register("agent", Arc::new(cut)).unwrap();
        assert!(reclaim(&n.svc, Class::Agent, u64::MAX).is_err());
        assert!(n.work("t-1/opencode.json").exists());
    }

    #[test]
    fn a_crash_after_the_delete_commits_leaves_no_tree() {
        let n = Node::new();
        n.task("t-1", "done", None);
        n.task("t-2", "done", None);
        n.task("t-kept", RUNNING, None);
        n.svc.reclaim(Class::Agent, u64::MAX).unwrap();
        assert_eq!(n.held(), ["tasks/t-kept"]);
        assert_eq!(n.trash().len(), 2, "removed only once the delete is down");
        assert!(!n.work("t-1").exists());
        // a crash inside the removal left a part of one
        fs::rename(n.work(".reclaim/t-1/home"), n.work(".reclaim/.0")).unwrap();
        start(n.svc.store()).unwrap().join().unwrap();
        assert_eq!(n.trash(), Vec::<OsString>::new());
        assert!(n.work("t-kept/opencode.json").exists());
    }

    #[test]
    fn no_reclaim_runs_between_a_settles_look_at_a_record_and_its_trees_move_back() {
        let n = Node::new();
        n.task("t-1", "done", None);
        // a step that rolled back left the tree in the trash
        fs::create_dir(n.work(TRASH)).unwrap();
        fs::rename(n.work("t-1"), n.work(".reclaim/t-1")).unwrap();
        let (go, wait) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let svc = n.svc.clone();
        let other = std::thread::spawn(move || {
            wait.recv().unwrap();
            svc.reclaim(Class::Agent, u64::MAX).unwrap();
            let _ = done.send(());
        });
        BETWEEN.set(Some(Box::new(move || {
            go.send(()).unwrap();
            // held out until the tree is back, it does not finish here
            let _ = finished.recv_timeout(Duration::from_millis(500));
        })));
        settle(&n.svc);
        other.join().unwrap();
        assert!(!n.has(TASKS_NS, "t-1"));
        assert!(!n.work("t-1").exists(), "a tree no record names");
        settle(&n.svc);
        assert_eq!(n.trash(), Vec::<OsString>::new());
    }

    #[test]
    fn no_tree_is_removed_while_the_store_cannot_say_whose_it_is() {
        let n = Node::new();
        n.task("t-1", "done", None);
        n.svc.reclaim(Class::Agent, u64::MAX).unwrap();
        let closed = Arc::new(NodeState::without_key(n.root(), "no identity is loaded"));
        start(&closed).unwrap().join().unwrap();
        assert_eq!(n.trash(), ["t-1"]);
    }

    #[test]
    fn the_removal_follows_no_link_and_takes_any_tree() {
        let n = Node::new();
        let out = tempfile::tempdir().unwrap();
        let kept = |p: &Path| {
            assert_eq!(
                fs::read_to_string(p.join("identity/mnemonic")).unwrap(),
                "words"
            );
        };
        for base in [out.path(), n.root()] {
            fs::create_dir_all(base.join("identity")).unwrap();
            fs::write(base.join("identity/mnemonic"), "words").unwrap();
        }
        // links out of the tree, to a directory, to a file and up the tree
        n.task("t-links", "done", None);
        symlink(out.path(), n.work("t-links/home/out")).unwrap();
        for up in ["../../..", "../../../.."] {
            // from the tree's place, and from the trash
            let (dir, file) = (format!("up{}", up.len()), format!("file{}", up.len()));
            symlink(format!("{up}/identity"), n.work("t-links").join(dir)).unwrap();
            let to = format!("{up}/identity/mnemonic");
            symlink(to, n.work("t-links").join(file)).unwrap();
        }
        symlink("nowhere", n.work("t-links/dangling")).unwrap();
        // the tree itself a link, and a plain file
        n.put(TASKS_NS, "t-link", "done", "{}");
        symlink(n.root().join("identity"), n.work("t-link")).unwrap();
        n.put(TASKS_NS, "t-file", "done", "{}");
        fs::write(n.work("t-file"), "x").unwrap();
        // a FIFO and read-only directories
        n.task("t-odd", "done", None);
        let fifo = std::ffi::CString::new(n.work("t-odd/fifo").to_str().unwrap()).unwrap();
        // SAFETY: `fifo` is a valid NUL-terminated path for this call's duration.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        for d in ["home/.cache/a", "home/.cache", "home", ""] {
            let read_only = Permissions::from_mode(0o500);
            fs::set_permissions(n.work("t-odd").join(d), read_only).unwrap();
        }
        // deeper than the descriptors or a path allow
        n.task("t-deep", "done", None);
        let mut at = Dir::open(&n.work("t-deep")).unwrap();
        for _ in 0..3000 {
            fs::create_dir(at.at("d")).unwrap();
            fs::write(at.at("f"), "x").unwrap();
            at = Dir::open(&at.at("d")).unwrap();
        }
        n.all();
        assert_eq!(n.held(), Vec::<String>::new());
        assert_eq!(fs::read_dir(n.work("")).unwrap().count(), 1, "the trash");
        kept(out.path());
        kept(n.root());
    }

    #[test]
    fn agent_work_as_a_link_is_not_followed_and_its_tasks_stay() {
        let n = Node::new();
        let out = tempfile::tempdir().unwrap();
        fs::create_dir_all(out.path().join("t-1")).unwrap();
        fs::write(out.path().join("t-1/x"), "x").unwrap();
        fs::create_dir_all(n.root().join("agent")).unwrap();
        symlink(out.path(), n.root().join("agent/work")).unwrap();
        n.put(TASKS_NS, "t-1", "done", "{}");
        n.talk("c-1", 1, 10);
        reclaim(&n.svc, Class::Agent, u64::MAX).unwrap();
        assert_eq!(n.held(), ["tasks/t-1"]);
        assert!(out.path().join("t-1/x").exists());
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_file_or_a_link_in_the_trashs_place_is_unlinked_and_the_order_kept() {
        let out = tempfile::tempdir().unwrap();
        fs::write(out.path().join("kept"), "x").unwrap();
        type Plant<'a> = (&'a str, &'a dyn Fn(&Path));
        let plants: [Plant<'_>; 4] = [
            ("a file", &|at| fs::write(at, "x").unwrap()),
            ("a link", &|at| symlink(out.path(), at).unwrap()),
            ("a dangling link", &|at| symlink("x", at).unwrap()),
            ("a closed directory", &|at| {
                DirBuilder::new().mode(0o000).create(at).unwrap();
            }),
        ];
        for (what, plant) in plants {
            let n = Node::new();
            n.task("t-1", "done", None);
            n.talk("c-1", 1, 10);
            plant(&n.work(TRASH));
            assert_eq!(n.next(), ["tasks/t-1"], "{what}");
            assert!(!n.work("t-1").exists());
            assert!(n.trash().is_empty());
            assert_eq!(fs::read_dir(out.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn with_no_trash_the_tasks_with_a_tree_stay_and_the_rest_goes() {
        let n = Node::new();
        n.task("t-tree", "done", None);
        n.put(TASKS_NS, "t-bare", "done", "{}");
        n.proposal("p-lone", DECIDED, None);
        n.talk("c-1", 1, 10);
        let held = n.held();
        // short of descriptors: the reclaim ends, so nothing goes out of its order
        for at in ["trash", "spool"] {
            ERROR.set(Some((at, libc::EMFILE)));
            assert!(reclaim(&n.svc, Class::Agent, u64::MAX).is_err());
            assert_eq!(n.held(), held, "{at}");
        }
        ERROR.set(Some(("trash", libc::ENOSPC)));
        n.all();
        assert_eq!(n.held(), ["tasks/t-tree"]);
        assert!(n.work("t-tree/opencode.json").exists());
        ERROR.set(None);
        assert_eq!(n.next(), ["tasks/t-tree"]);
        assert!(!n.work("t-tree").exists());
    }

    #[test]
    fn a_tree_that_cannot_be_moved_keeps_its_task_and_the_others_go() {
        let n = Node::new();
        n.task("t-stuck", "done", None);
        n.task("t-2", "done", None);
        // a name already taken in the trash, by a tree that is not empty
        fs::create_dir_all(n.work(".reclaim/t-stuck/x")).unwrap();
        n.svc.reclaim(Class::Agent, u64::MAX).unwrap();
        assert_eq!(n.held(), ["tasks/t-stuck"]);
        assert!(n.work("t-stuck/opencode.json").exists());
        assert!(!n.work("t-2").exists());
    }

    #[test]
    fn the_daemons_start_registers_the_reclaimer() {
        let t = tempfile::tempdir().unwrap();
        let layout = crate::daemon::DaemonLayout {
            root: t.path().to_path_buf(),
            etc: t.path().join("etc"),
        };
        let started = crate::daemon::state::start(&layout, None);
        let svc = StateService::of(Arc::clone(started.store()));
        assert!(!svc.is_protected(CONVERSATIONS_NS, "chat"));
        assert!(!svc.is_protected(TASKS_NS, "done") && svc.is_protected(TASKS_NS, RUNNING));
        assert!(svc.is_protected(PROPOSALS_NS, UNDECIDED));
        assert!(svc.is_protected(DECISIONS_NS, PENDING));
        assert!(svc.register("agent/tasks", Arc::new(Nothing)).is_err());
    }

    struct Nothing;

    impl Reclaimer for Nothing {
        fn reclaim(&self, _r: &mut Reclaim<'_>) -> Result<(), ServiceError> {
            Ok(())
        }
    }
}
