//! Layer 8 (`os/8-storage/README.md` §2.4 rules 2 to 4 and 6; §2.2 rule 8; §4.5 `full`; row D6):
//! the proposal and task spool, one hand-off rule.
//!
//! **The spool** (§2.1, §2.4 rule 1): the agent holds no key, so it writes each proposal to
//! `agent/proposals/<id>.json` and each task to `agent/tasks/<id>.json`, atomically (a
//! `.tmp-<anything>` in the same directory, `fsync`, `rename`), and `111d` takes them into its
//! encrypted node-state store. A file is plaintext on flash from the agent's rename until it is
//! taken (§2.4 rule 6): sub-second while the relay is subscribed to the agent's events, otherwise
//! until the next sweep.
//!
//! **When a file is taken** (§2.4 rule 2): on its event ([`on_event`], the relay's events hook,
//! `N/dashboard/api_v1/relay.rs`): a proposal on `proposal.written`, a task on every terminal task
//! event (`task.done`, `task.failed`, `task.orphaned`, `task.refused`), `task.done`'s proposal
//! with it; never gated on the relay's wall-clock freshness test (`is_fresh`), so an event the
//! relay replays from before its start hands its file over too. And by a sweep ([`sweep_with`]:
//! one `readdir` of each directory, no timer) at the named moments only: daemon start ([`sweep`],
//! from `state::start`, after the J2 fold and the legacy import), every (re)subscription to the
//! agent's events (the relay replays only the last 50, so an event missed while unsubscribed is
//! made good whatever its timestamp), and before `GET /api/v1/proposals`, `GET
//! /api/v1/proposals/{id}` and the decision route answer (`N/dashboard/api_v1/proposals.rs`), so a
//! file whose event was missed, or one a harness seeded with no agent running, is ingested and
//! listed.
//!
//! **How** (each take): only `<valid id>.json` ([`spool_id`]), never a `.tmp-` name; read as
//! untrusted bytes with the proposals route's rules (a regular file, never a link, at most
//! [`MAX_FILE`], 1 MiB, `N/dashboard/api_v1/proposals.rs`; sizes before the parse); parsed
//! ([`check`]): a proposal as the route parses it (an object, every field the route reads, its `id`
//! the file's name, its `kind` one of the contract's `KINDS`), a task as an object whose `id` is the
//! file's name and whose `state` is the agent's. Then J9's spool
//! [`ingest`](StateService::ingest): the record inserted by id (`INSERT OR IGNORE`) in one
//! transaction committed `synchronous = FULL`, its body the file's bytes as the agent wrote them,
//! its state [`UNDECIDED`] for a proposal (the decision routes mark it decided with its record) or
//! the task's own; and only then the file unlinked, if it is still the file that was read (its
//! device and inode). A crash between the commit and the unlink leaves the file, and its next take
//! finds the id in the store, writes nothing and unlinks it ([`Taken::Repeated`]).
//!
//! **What stays** (§2.4 rules 3 and 4): a `running` task stays in `tasks/` (its terminal event, or
//! the next sweep that finds it finished, takes it); a file that does not parse (or that is no
//! regular file, a link, larger than [`MAX_FILE`], a proposal of a kind or a task in a state this
//! release does not know) is never ingested and never deleted, and is counted for the Storage
//! page's `unreadable_agent_files` notice ([`unreadable`], row D14's); it is logged once, by its
//! name and the parser's line and column, never its content. A proposal of an unknown kind stays
//! because no route shows or decides one (`502`): in the store it would be undecided, and so kept
//! from every reclaim, for good; its file is taken by the release that knows the kind.
//!
//! **What the legacy import left** (row D8; `state/legacy.rs`). A proposal whose decision's file
//! `agent/decisions/<id>.json` still stands with no record in the store was decided under an older
//! release: it stays, counted, never ingested, or it would read open and be applied twice. And
//! after an import that stopped, or kept such a file, the files that stand then are ingested and
//! not unlinked for the rest of the run ([`keep_standing`]; [`Taken::Stays`]): the next start's
//! import keeps them under `agent/legacy-v0/`, where a revert finds them.
//!
//! **A sweep's work is bounded** ([`MAX_REMEMBERED`]), whatever the agent leaves: a file it leaves
//! is read once and costs its `fstat` while it is unchanged, and past that many files left it opens
//! no file it does not know: those are counted from their names, and one line says so. Their own
//! events still take them, as does a sweep once the others are gone.
//!
//! **`full`** (§4.5): the ingest is written whatever the class's state, `full` included, as a
//! decision is, so a new proposal is never left plaintext and unlisted. **The store unavailable**
//! (§2.2 rule 8): nothing is ingested and every file stays: a store closed for the run (no key, a
//! newer schema, a damaged file) is never asked and nothing is read; an open or a write that fails
//! ends the sweep at that file, the files from there on untouched, for the next moment.
//!
//! **Never adds** (§1 rule 2): a timer, a watcher, a sweep beyond the named moments, a write while
//! the spool is empty (a sweep of an empty spool is two `readdir`: the store is not opened). The
//! only memory is the names of the files left per node root (at most [`MAX_REMEMBERED`]).

use super::legacy;
use super::service::{ServiceError, StateService, DECISIONS_NS, PROPOSALS_NS, SPOOL};
use crate::daemon::dashboard::api_v1::proposals::KINDS;
use crate::daemon::DaemonLayout;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The proposals' spool directory under the node root (§2.1; `N/dashboard/api_v1/proposals.rs`).
pub const PROPOSALS_DIR: &str = "agent/proposals";
/// The tasks' spool directory under the node root (§2.1).
pub const TASKS_DIR: &str = "agent/tasks";
/// The tasks' namespace in the node-state store (§2.2 rule 5).
pub const TASKS_NS: &str = SPOOL[1];
/// The largest spool file read: the proposals route's untrusted-file cap (1 MiB,
/// `N/dashboard/api_v1/proposals.rs`), equal to J9's largest body, so every file read fits one
/// record. A larger file is unreadable, its bytes never read.
pub const MAX_FILE: u64 = 1 << 20;
/// A proposal's state from its ingest until its decision completes (§4.4: "never an undecided
/// proposal"); the decision marks it [`DECIDED`](super::service::DECIDED).
pub const UNDECIDED: &str = "undecided";
/// A task the agent is still running (`A/src/store.rs` `TaskState`): it stays in `tasks/`
/// (§2.4 rule 3).
pub const RUNNING: &str = "running";
/// The agent's finished task states (`A/src/store.rs` `TaskState`; an orphan is marked `failed`,
/// `A/src/tasks.rs`): a task in one of them is ingested with it. A state outside these and
/// [`RUNNING`] is a newer agent's this release cannot read: the file stays, counted.
pub const FINISHED: [&str; 3] = ["done", "failed", "refused"];
/// The agent's temp-file prefix (§2.4 rule 1): never a spool file.
pub const TMP_PREFIX: &str = ".tmp-";
/// The agent events that hand a spool file over (§2.4 rule 2): a proposal on `proposal.written`,
/// a task on every terminal task event (`A/src/tasks.rs`).
pub const HANDS_OVER: [&str; 5] = [
    "proposal.written",
    "task.done",
    "task.failed",
    "task.orphaned",
    "task.refused",
];

/// The most files left (unreadable ones and running tasks) remembered per node root. Past it a
/// sweep opens no file it does not know and counts it ([`unreadable`]) from its name.
pub const MAX_REMEMBERED: usize = 1024;

/// The two kinds of spool file (§2.4 rule 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// `agent/proposals/<id>.json`, into [`PROPOSALS_NS`].
    Proposal,
    /// `agent/tasks/<id>.json`, into [`TASKS_NS`].
    Task,
}

impl Kind {
    /// Both kinds, in the order a sweep reads their directories.
    pub const ALL: [Kind; 2] = [Kind::Proposal, Kind::Task];

    /// The spool directory under the node root.
    pub fn dir(self) -> &'static str {
        match self {
            Kind::Proposal => PROPOSALS_DIR,
            Kind::Task => TASKS_DIR,
        }
    }

    /// The store namespace it is ingested into.
    pub fn ns(self) -> &'static str {
        match self {
            Kind::Proposal => PROPOSALS_NS,
            Kind::Task => TASKS_NS,
        }
    }

    /// `<root>/<dir>/<id>.json`.
    pub fn path(self, root: &Path, id: &str) -> PathBuf {
        root.join(self.dir()).join(format!("{id}.json"))
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Proposal => "proposal",
            Kind::Task => "task",
        })
    }
}

/// Why a spool file is not ingested and stays (§2.4 rule 4): display text naming no content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable(pub String);

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What one take of a spool file came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taken {
    /// No such file: taken already, or never written.
    Absent,
    /// Ingested now with this `seq`, committed `FULL`, then unlinked.
    Ingested(i64),
    /// The store held its id already (a crash between commit and unlink, or a second take of the
    /// same file): nothing written, the file unlinked.
    Repeated,
    /// Taken before in this run and not unlinked: the legacy import left it ([`keep_standing`]).
    /// Nothing read, nothing written.
    Stays,
    /// A `running` task: it stays in `tasks/` (§2.4 rule 3).
    Running,
    /// It does not parse, or its decision waits for the legacy import: it stays, counted (§2.4
    /// rule 4).
    Unreadable(Unreadable),
    /// The store did not take it (unavailable, or a write that failed): it stays, and so does
    /// every file after it in a sweep.
    Kept(String),
}

/// What one sweep ([`sweep_with`]) did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Swept {
    /// Files ingested now, each then unlinked (but one [`keep_standing`] holds).
    pub ingested: u64,
    /// Files whose id the store held already, unlinked with nothing written (the same but).
    pub repeated: u64,
    /// Files taken before in this run that [`keep_standing`] holds.
    pub stays: u64,
    /// Running tasks left in `tasks/`.
    pub running: u64,
    /// Files that do not parse, left and counted, with those past [`MAX_REMEMBERED`] not opened.
    pub unreadable: u64,
    /// The store did not take a file (unavailable, or a failed write): the sweep stopped there and
    /// the files stay; with the store closed for the run nothing was read.
    pub store_failed: bool,
}

/// A spool file's stamp from its `fstat`: device, inode, size and change time. A file the agent
/// replaced (a rename: a new inode) or one changed in place (a new size or change time) reads anew;
/// the unlink checks the device and inode only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    ctime: (i64, i64),
}

impl Stamp {
    /// The file it names: its device and inode.
    fn file(&self) -> FileId {
        (self.dev, self.ino)
    }

    fn of(m: &fs::Metadata) -> Stamp {
        Stamp {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
    }
}

/// A file's device and inode: the file itself, whatever takes its name after it.
type FileId = (u64, u64);

/// What a file the spool left was found to be (§2.4 rules 3 and 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Left {
    /// A `running` task; any other is unreadable.
    running: bool,
    /// The stamp it was read at (`None`: nothing to stamp, a link).
    stamp: Option<Stamp>,
}

/// What the spool remembers per node root: the files it left, so a sweep reads an unchanged one no
/// more than its `fstat`.
#[derive(Debug, Default)]
struct Seen {
    /// By kind and id, at most [`MAX_REMEMBERED`].
    left: BTreeMap<(Kind, String), Left>,
    /// Those the last whole sweep counted beyond [`MAX_REMEMBERED`].
    beyond: u64,
    /// Whether the log says there are any.
    told: bool,
    /// The files the legacy import left ([`keep_standing`]), never unlinked in this run; its stamp
    /// for one taken since.
    held: BTreeMap<FileId, Option<Stamp>>,
}

impl Seen {
    /// The unreadable files among those remembered.
    fn unread(&self) -> u64 {
        u64::try_from(self.left.values().filter(|l| !l.running).count()).unwrap_or(u64::MAX)
    }

    fn count(&self) -> u64 {
        self.unread().saturating_add(self.beyond)
    }

    fn full(&self) -> bool {
        self.left.len() >= MAX_REMEMBERED
    }

    fn known(&self, kind: Kind, id: &str) -> Option<Left> {
        self.left.get(&(kind, id.to_string())).copied()
    }

    /// Remember (`kind`, `id`) as `left`; whether it is remembered (a new one needs room).
    fn note(&mut self, kind: Kind, id: &str, left: Left) -> bool {
        let key = (kind, id.to_string());
        if self.full() && !self.left.contains_key(&key) {
            return false;
        }
        self.left.insert(key, left);
        true
    }

    /// Whether the file at `path` is one the legacy import left, taken since and unchanged: one
    /// `lstat`, and none in a run whose import left nothing.
    fn stays(&self, path: &Path) -> bool {
        !self.held.is_empty()
            && fs::symlink_metadata(path).is_ok_and(|m| {
                let now = Stamp::of(&m);
                self.held.get(&now.file()) == Some(&Some(now))
            })
    }

    fn forget(&mut self, kind: Kind, id: &str) {
        self.left.remove(&(kind, id.to_string()));
    }

    /// Log once that files are left beyond [`MAX_REMEMBERED`].
    fn tell_beyond(&mut self, root: &Path) {
        if !std::mem::replace(&mut self.told, true) {
            log(&format!(
                "more than {MAX_REMEMBERED} files stay unread in {}: a sweep opens no other until \
                 some are gone",
                root.join("agent").display()
            ));
        }
    }
}

/// One line on stderr: names and reasons, never a file's content.
fn log(line: &str) {
    #[cfg(test)]
    tests::LINES.with(|n| n.set(n.get() + 1));
    eprintln!("111 spool: {line}");
}

/// The spool of one node root (one in the daemon; tests use many).
#[derive(Debug, Default)]
struct Spool {
    /// Taken by every sweep and event of the root, off the runtime's workers: a sweep, an event and
    /// a route's sweep never take the same file at once.
    seen: Mutex<Seen>,
    /// [`Seen::count`] after the last sweep or event, read without waiting on one.
    count: AtomicU64,
}

static SPOOLS: Mutex<BTreeMap<PathBuf, Arc<Spool>>> = Mutex::new(BTreeMap::new());

fn spool_of(root: &Path) -> Arc<Spool> {
    let mut all = SPOOLS.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(all.entry(root.to_path_buf()).or_default())
}

fn lock(s: &Mutex<Seen>) -> MutexGuard<'_, Seen> {
    s.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The unreadable agent files under `root` the spool found (§2.4 rule 4: the Storage page's
/// `unreadable_agent_files` notice, row D14's): as of the last sweep, with the events since. Reads
/// nothing on disk and waits on no sweep.
pub fn unreadable(root: &Path) -> u64 {
    spool_of(root).count.load(SeqCst)
}

/// The id of a spool file name (§2.4 rule 2): `<valid id>.json`, never a `.tmp-` name; `None` for
/// any other name.
pub fn spool_id(name: &OsStr) -> Option<&str> {
    let name = name.to_str()?;
    if name.starts_with(TMP_PREFIX) {
        return None;
    }
    let id = name.strip_suffix(".json")?;
    super::service::valid_id(id).then_some(id)
}

/// A proposal as the proposals route reads it (`N/dashboard/api_v1/proposals.rs` `ProposalFile`):
/// every field it needs, extra ones ignored (additive evolution).
#[derive(Deserialize)]
#[allow(dead_code)] // the fields are parsed to check the shape; the bytes are what is stored
struct ProposalFile {
    #[serde(default = "schema_one")]
    schema: u32,
    id: String,
    #[serde(default)]
    node_id: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
    kind: String,
    title: String,
    body: String,
    created_at: String,
}

fn schema_one() -> u32 {
    1
}

/// What 111d reads of a task (`A/src/store.rs` `Task`): its id, its state and its proposal; the
/// rest is stored as the agent wrote it.
#[derive(Deserialize)]
#[allow(dead_code)] // parsed to check the shape
struct TaskFile {
    id: String,
    state: String,
    #[serde(default)]
    proposal_id: Option<String>,
}

/// Parse a spool file's bytes (§2.4 rule 2): the state its record takes, or why it does not parse
/// (§2.4 rule 4). A proposal must parse as the proposals route parses it, as one JSON object whose
/// `id` is `id` and whose `kind` is one of the contract's [`KINDS`]; a task as one JSON object whose
/// `id` is `id` and whose `state` is the agent's:
/// [`RUNNING`] (the caller leaves it) or one of [`FINISHED`]. The row D8 legacy import reads the
/// same files.
pub fn check(kind: Kind, id: &str, bytes: &[u8]) -> Result<&'static str, Unreadable> {
    // one object: a struct also deserializes from an array, which no agent writes
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(Unreadable("not a JSON object".into()));
    }
    let named = |found: &str| {
        if found == id {
            Ok(())
        } else {
            Err(Unreadable("its id does not match its file name".into()))
        }
    };
    match kind {
        Kind::Proposal => {
            let p: ProposalFile = serde_json::from_slice(bytes).map_err(parse_error)?;
            named(&p.id)?;
            if !KINDS.contains(&p.kind.as_str()) {
                return Err(Unreadable(
                    "a proposal kind this release does not know".into(),
                ));
            }
            Ok(UNDECIDED)
        }
        Kind::Task => {
            let t: TaskFile = serde_json::from_slice(bytes).map_err(parse_error)?;
            named(&t.id)?;
            if t.state == RUNNING {
                return Ok(RUNNING);
            }
            FINISHED
                .iter()
                .find(|s| **s == t.state)
                .copied()
                .ok_or_else(|| Unreadable("a task state this release does not know".into()))
        }
    }
}

/// The parser's verdict, by class, line and column: never the content it read.
fn parse_error(e: serde_json::Error) -> Unreadable {
    use serde_json::error::Category;
    let what = match e.classify() {
        Category::Io => "unreadable",
        Category::Syntax => "not JSON",
        Category::Data => "not the agent's shape",
        Category::Eof => "cut short",
    };
    Unreadable(format!("{what} (line {}, column {})", e.line(), e.column()))
}

/// Why a file found unreadable and unchanged since is still unreadable (it was not read again).
const UNCHANGED: &str = "unchanged since it was found unreadable";

/// Why a proposal decided under an older release stays ([`decided_before`]).
const WAITS: &str = "its decision under agent/decisions/ is not imported yet";

/// What opening a spool file found.
enum Opened {
    /// No such file.
    Absent,
    /// The file left before, unchanged since (its [`Stamp`]): not read again.
    Unchanged,
    /// Its bytes, and its stamp.
    Read(Vec<u8>, Stamp),
}

/// The file at `path`, read as untrusted bytes with the proposals route's rules: a regular file,
/// never a link (opened `O_NOFOLLOW`, never waited on: `O_NONBLOCK`), at most [`MAX_FILE`] (from
/// its `fstat`, before a byte is read); not read when its stamp is `known`, a file left before and
/// unchanged since. Why it is unreadable, with its stamp when it has one.
fn read_untrusted(
    path: &Path,
    known: Option<Stamp>,
) -> Result<Opened, (Unreadable, Option<Stamp>)> {
    let unreadable = |why: String, stamp: Option<Stamp>| Err((Unreadable(why), stamp));
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Opened::Absent),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return unreadable("a symbolic link".into(), None)
        }
        Err(e) => return unreadable(format!("it does not open ({})", e.kind()), None),
    };
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(e) => return unreadable(format!("no status ({})", e.kind()), None),
    };
    let stamp = Stamp::of(&meta);
    if known == Some(stamp) {
        return Ok(Opened::Unchanged);
    }
    if !meta.file_type().is_file() {
        return unreadable("not a regular file".into(), Some(stamp));
    }
    if meta.len() > MAX_FILE {
        return unreadable(format!("larger than {MAX_FILE} bytes"), Some(stamp));
    }
    #[cfg(test)]
    tests::READS.with(|n| n.set(n.get() + 1));
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    if let Err(e) = file.take(MAX_FILE + 1).read_to_end(&mut bytes) {
        return unreadable(format!("a read failed ({})", e.kind()), Some(stamp));
    }
    if bytes.len() as u64 > MAX_FILE {
        return unreadable(format!("larger than {MAX_FILE} bytes"), Some(stamp));
    }
    Ok(Opened::Read(bytes, stamp))
}

/// Unlink `path` when it is still the file that was read (`read`'s device and inode): a file
/// renamed over it since is left for its own take. A failed unlink leaves the file, which the next
/// take finds in the store ([`Taken::Repeated`]).
fn unlink_read(path: &Path, read: Stamp) {
    match fs::symlink_metadata(path) {
        Ok(m) if (m.dev(), m.ino()) == (read.dev, read.ino) => {
            if let Err(e) = fs::remove_file(path) {
                if e.kind() != io::ErrorKind::NotFound {
                    log(&format!(
                        "{} was ingested and stays until the next sweep: {}",
                        path.display(),
                        e.kind()
                    ));
                }
            }
        }
        _ => {}
    }
}

/// Whether proposal `id` was decided under an older release and its decision is not in the store
/// (row D8): it would read open there.
fn decided_before(svc: &StateService, root: &Path, id: &str) -> Result<bool, ServiceError> {
    Ok(legacy::decision_waits(root, id) && svc.get(DECISIONS_NS, id)?.is_none())
}

/// Take one spool file (§2.4 rules 2 to 4): read, parse, ingest by id `FULL`, then unlink, but one
/// of `held`; see [`Taken`] for what stays. `known`: what it was left as before, so an unchanged
/// one is not read again. Also the stamp it was read at. `id` must be a valid id (checked again
/// here: a path is built from it).
fn take(
    svc: &StateService,
    root: &Path,
    kind: Kind,
    id: &str,
    known: Option<Left>,
    held: &BTreeMap<FileId, Option<Stamp>>,
) -> (Taken, Option<Stamp>) {
    if !super::service::valid_id(id) {
        return (Taken::Absent, None);
    }
    let path = kind.path(root, id);
    let known_stamp = known.and_then(|k| k.stamp);
    let (bytes, stamp) = match read_untrusted(&path, known_stamp) {
        Ok(Opened::Read(bytes, stamp)) => (bytes, stamp),
        Ok(Opened::Absent) => return (Taken::Absent, None),
        Ok(Opened::Unchanged) if known.is_some_and(|k| k.running) => {
            return (Taken::Running, known_stamp)
        }
        Ok(Opened::Unchanged) => {
            let why = Unreadable(UNCHANGED.into());
            return (Taken::Unreadable(why), known_stamp);
        }
        Err((why, stamp)) => return (Taken::Unreadable(why), stamp),
    };
    let state = match check(kind, id, &bytes) {
        Ok(RUNNING) => return (Taken::Running, Some(stamp)),
        Ok(state) => state,
        Err(why) => return (Taken::Unreadable(why), Some(stamp)),
    };
    if kind == Kind::Proposal {
        match decided_before(svc, root, id) {
            Ok(false) => {}
            Ok(true) => return (Taken::Unreadable(Unreadable(WAITS.into())), Some(stamp)),
            Err(e) => return (Taken::Kept(e.to_string()), Some(stamp)),
        }
    }
    let taken = match svc.ingest(kind.ns(), id, state, &bytes) {
        Ok(Some(seq)) => Taken::Ingested(seq),
        Ok(None) => Taken::Repeated,
        Err(e) => return (Taken::Kept(e.to_string()), Some(stamp)),
    };
    if !held.contains_key(&stamp.file()) {
        unlink_read(&path, stamp);
    }
    (taken, Some(stamp))
}

/// Whether the store is closed for the run (§2.2 rule 8: no key, a newer schema, a damaged file):
/// nothing is read then. A failure a later use may not meet is retried by the first ingest.
fn closed_for_the_run(svc: &StateService) -> bool {
    svc.store().unavailable().is_some_and(|r| r.is_sticky())
}

/// Take (`kind`, `id`), `known` what it was left as before, and note what it came to in `seen`: a
/// file left is remembered at its stamp, an unreadable one logged once (its name and why, never its
/// content); any other is forgotten, a held one's stamp kept so it is not read again.
fn take_noted(
    svc: &StateService,
    root: &Path,
    seen: &mut Seen,
    kind: Kind,
    id: &str,
    known: Option<Left>,
) -> Taken {
    if seen.stays(&kind.path(root, id)) {
        return Taken::Stays;
    }
    let (taken, stamp) = take(svc, root, kind, id, known, &seen.held);
    let running = taken == Taken::Running;
    if !running && !matches!(taken, Taken::Unreadable(_)) {
        seen.forget(kind, id);
        if let (Taken::Ingested(_) | Taken::Repeated, Some(stamp)) = (&taken, stamp) {
            if let Some(held) = seen.held.get_mut(&stamp.file()) {
                *held = Some(stamp);
            }
        }
        return taken;
    }
    if !seen.note(kind, id, Left { running, stamp }) {
        seen.tell_beyond(root);
    } else if let Taken::Unreadable(why) = &taken {
        if known.is_none_or(|k| k.running) {
            log(&format!(
                "{} stays unread: {why}",
                kind.path(root, id).display()
            ));
        }
    }
    taken
}

/// After a legacy import that left a proposal's or a task's file (row D8;
/// [`legacy::Report::leaves_spool_files`]), before any sweep: the files that stand in the spool now
/// may be an older release's, which its revert looks for (J8 "kept"), so no sweep and no event of
/// this run unlinks one of them. One `readdir` of each directory and one `lstat` per file; a file
/// the agent renames over one is its own, unlinked as ever.
pub fn keep_standing(root: &Path) {
    let spool = spool_of(root);
    let mut seen = lock(&spool.seen);
    for kind in Kind::ALL {
        for entry in fs::read_dir(root.join(kind.dir()))
            .into_iter()
            .flatten()
            .flatten()
        {
            if spool_id(&entry.file_name()).is_none() {
                continue;
            }
            if let Ok(m) = fs::symlink_metadata(entry.path()) {
                seen.held.insert(Stamp::of(&m).file(), None);
            }
        }
    }
}

/// The spool sweep at daemon start (§2.4 rule 2; T0's order in `state::start`: after the J2 fold
/// and the legacy import, before the daemon serves), into the daemon's store
/// ([`StateService::current`]); no store started, nothing.
pub fn sweep(layout: &DaemonLayout) {
    if let Some(svc) = StateService::current() {
        sweep_with(&svc, &layout.root);
    }
}

/// One sweep of the spool under `root` into `svc`'s store (§2.4 rule 2): one `readdir` of each
/// kind's directory (`agent/proposals/` before `agent/tasks/`), each `<valid id>.json` taken (read,
/// parsed, ingested, unlinked). The moments that call it are the named ones only: daemon start
/// ([`sweep`]), every (re)subscription to the agent's events (the relay's hook), and before the
/// proposals routes answer. The store closed for the run: nothing is read; a file the store does
/// not take ends the sweep there (§2.2 rule 8). The unreadable count ([`unreadable`]) becomes what
/// this sweep found; a sweep that stopped early only adds what it found and forgets what it took. A
/// file left and unchanged since costs its `fstat` only, and with [`MAX_REMEMBERED`] files left no
/// other is opened.
pub fn sweep_with(svc: &StateService, root: &Path) -> Swept {
    let mut out = Swept::default();
    if closed_for_the_run(svc) {
        out.store_failed = true;
        return out;
    }
    let spool = spool_of(root);
    blocking(|| {
        let mut seen = lock(&spool.seen);
        let mut found = Seen {
            told: seen.told,
            held: std::mem::take(&mut seen.held),
            ..Seen::default()
        };
        'dirs: for kind in Kind::ALL {
            let dir = root.join(kind.dir());
            let entries = match fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    log(&format!("{} unread: {}", dir.display(), e.kind()));
                    continue;
                }
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(id) = spool_id(&name) else { continue };
                let known = seen.known(kind, id);
                if known.is_none() && found.full() {
                    out.unreadable += 1;
                    continue;
                }
                match take_noted(svc, root, &mut found, kind, id, known) {
                    Taken::Running => out.running += 1,
                    Taken::Unreadable(_) => out.unreadable += 1,
                    Taken::Ingested(_) => {
                        out.ingested += 1;
                        seen.forget(kind, id);
                    }
                    Taken::Repeated => {
                        out.repeated += 1;
                        seen.forget(kind, id);
                    }
                    Taken::Stays => out.stays += 1,
                    Taken::Absent => seen.forget(kind, id),
                    Taken::Kept(e) => {
                        log(&format!(
                            "the store did not take {}; it and the files after it stay: {e}",
                            kind.path(root, id).display()
                        ));
                        seen.forget(kind, id);
                        out.store_failed = true;
                        break 'dirs;
                    }
                }
            }
        }
        if out.store_failed {
            seen.told |= found.told;
            seen.held = found.held;
            for ((kind, id), left) in found.left {
                seen.note(kind, &id, left);
            }
        } else {
            found.beyond = out.unreadable.saturating_sub(found.unread());
            if found.beyond > 0 {
                found.tell_beyond(root);
            } else {
                found.told = false;
            }
            *seen = found;
        }
        spool.count.store(seen.count(), SeqCst);
    });
    out
}

/// Whether an agent event of `kind` hands a spool file over ([`HANDS_OVER`]).
pub fn hands_over(kind: &str) -> bool {
    HANDS_OVER.contains(&kind)
}

/// The relay's events hook (§2.4 rule 2): the spool file an agent event names, taken. A proposal
/// on `proposal.written`; a task on every terminal task event (`task.done`, `task.failed`,
/// `task.orphaned`, `task.refused`), and `task.done`'s proposal first (a task's proposal is
/// journaled only as `task.done`). Never gated on the event's time. Other kinds, and ids that are
/// not valid, take nothing. What each named file came to, in order.
pub fn on_event(
    svc: &StateService,
    root: &Path,
    kind: &str,
    detail: Option<&Value>,
) -> Vec<(Kind, String, Taken)> {
    let named = |key: &str| {
        detail
            .and_then(|d| d.get(key))
            .and_then(Value::as_str)
            .filter(|id| super::service::valid_id(id))
            .map(str::to_string)
    };
    let wanted: Vec<(Kind, String)> = match kind {
        "proposal.written" => named("proposal_id")
            .map(|id| (Kind::Proposal, id))
            .into_iter()
            .collect(),
        "task.done" | "task.failed" | "task.orphaned" | "task.refused" => {
            let proposal = named("proposal_id").map(|id| (Kind::Proposal, id));
            let task = named("task_id").map(|id| (Kind::Task, id));
            proposal.into_iter().chain(task).collect()
        }
        _ => Vec::new(),
    };
    if wanted.is_empty() || closed_for_the_run(svc) {
        return Vec::new();
    }
    let spool = spool_of(root);
    blocking(|| {
        let mut seen = lock(&spool.seen);
        let mut out = Vec::with_capacity(wanted.len());
        for (k, id) in wanted {
            let known = seen.known(k, &id);
            let taken = take_noted(svc, root, &mut seen, k, &id, known);
            let kept = matches!(taken, Taken::Kept(_));
            if let Taken::Kept(e) = &taken {
                log(&format!(
                    "the store did not take {}; it stays: {e}",
                    k.path(root, &id).display()
                ));
            }
            out.push((k, id, taken));
            if kept {
                break;
            }
        }
        spool.count.store(seen.count(), SeqCst);
        out
    })
}

/// Runs `f`, which waits on the disk, without holding a runtime worker (the store's own rule,
/// `state/mod.rs`): under `block_in_place` on a worker of a multi-thread runtime, in place anywhere
/// else (a current-thread runtime, the blocking pool, a plain thread).
fn blocking<R>(f: impl FnOnce() -> R) -> R {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::service::Class;
    use super::super::{db_path, Durability, NodeState, StateError};
    use super::*;
    use mesh111::keys::ModeS;
    use serde_json::json;
    use std::cell::Cell;
    use std::io::Write;
    use std::os::unix::fs::symlink;
    use zeroize::Zeroizing;

    thread_local! {
        /// The spool files read past their `fstat`, and the lines logged, on this thread.
        pub(super) static READS: Cell<u64> = const { Cell::new(0) };
        pub(super) static LINES: Cell<u64> = const { Cell::new(0) };
    }

    /// The reads and the lines `f` made.
    fn work(f: impl FnOnce()) -> (u64, u64) {
        let before = (READS.get(), LINES.get());
        f();
        (READS.get() - before.0, LINES.get() - before.1)
    }

    fn keys() -> ModeS {
        ModeS::new(Zeroizing::new([6u8; 32]), [6 ^ 0x5a; 32])
    }

    /// The store under `root`, keyed (a new handle per call: a daemon start).
    fn service(root: &Path) -> StateService {
        StateService::of(Arc::new(NodeState::new(root, &keys())))
    }

    fn proposal(id: &str, created_at: &str) -> Vec<u8> {
        serde_json::to_vec_pretty(&json!({
            "schema": 1, "id": id, "node_id": null, "task_id": null, "kind": "chat",
            "title": format!("title of {id}"), "body": "## Summary\nDo it.",
            "created_at": created_at,
        }))
        .unwrap()
    }

    fn task(id: &str, state: &str, proposal_id: Option<&str>) -> Vec<u8> {
        serde_json::to_vec_pretty(&json!({
            "schema": 1, "id": id, "kind": "diagnose", "refs": [], "note": null, "state": state,
            "proposal_id": proposal_id, "created_at": "2026-12-13T10:00:00Z",
            "finished_at": (state != RUNNING).then_some("2026-12-13T10:01:00Z"),
        }))
        .unwrap()
    }

    /// The agent's write (§2.4 rule 1): a `.tmp-` file, then a rename.
    fn spool(root: &Path, kind: Kind, id: &str, bytes: &[u8]) -> PathBuf {
        let dir = root.join(kind.dir());
        fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join(format!("{TMP_PREFIX}{id}"));
        fs::write(&tmp, bytes).unwrap();
        let path = kind.path(root, id);
        fs::rename(&tmp, &path).unwrap();
        path
    }

    fn stored(svc: &StateService, kind: Kind, id: &str) -> Option<(String, Vec<u8>)> {
        svc.get(kind.ns(), id).unwrap().map(|r| (r.state, r.body))
    }

    fn files(root: &Path, kind: Kind) -> Vec<String> {
        let mut names: Vec<String> = match fs::read_dir(root.join(kind.dir())) {
            Ok(rd) => rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => Vec::new(),
        };
        names.sort();
        names
    }

    /// G13 (4): a proposal is ingested on `proposal.written`, its body the file as the agent wrote
    /// it, its state undecided, committed, then the file unlinked; an event names nothing else.
    #[test]
    fn a_proposal_is_ingested_on_its_event() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let bytes = proposal("prop-a", "2026-12-13T10:00:00Z");
        let path = spool(t.path(), Kind::Proposal, "prop-a", &bytes);
        let other = spool(t.path(), Kind::Proposal, "prop-b", &proposal("prop-b", "x"));

        let detail = json!({"proposal_id": "prop-a", "kind": "chat", "title": "t"});
        let out = on_event(&svc, t.path(), "proposal.written", Some(&detail));
        assert!(
            matches!(out.as_slice(), [(Kind::Proposal, id, Taken::Ingested(_))] if id == "prop-a"),
            "{out:?}"
        );
        assert_eq!(
            stored(&svc, Kind::Proposal, "prop-a"),
            Some((UNDECIDED.to_string(), bytes))
        );
        assert!(!path.exists(), "unlinked after the commit");
        // the event named one file: the other waits for its own event or a sweep
        assert!(other.exists());
        assert_eq!(stored(&svc, Kind::Proposal, "prop-b"), None);
        // a second event for the same id finds no file and writes nothing
        let again = on_event(&svc, t.path(), "proposal.written", Some(&detail));
        assert!(
            matches!(again.as_slice(), [(_, _, Taken::Absent)]),
            "{again:?}"
        );
        // kinds that hand nothing over, and ids that are not ids, take nothing
        for (kind, detail) in [
            ("chat.turn", json!({"proposal_id": "prop-b"})),
            ("task.started", json!({"task_id": "prop-b"})),
            ("proposal.written", json!({"proposal_id": "../prop-b"})),
            ("proposal.written", json!({"proposal_id": 7})),
            ("proposal.written", json!({})),
        ] {
            assert!(on_event(&svc, t.path(), kind, Some(&detail)).is_empty());
        }
        assert!(on_event(&svc, t.path(), "proposal.written", None).is_empty());
        assert!(other.exists());
    }

    /// `<root>/agent/decisions/<id>.json` as release N-1 wrote one.
    fn older_decision(root: &Path, id: &str) {
        let dir = root.join("agent/decisions");
        fs::create_dir_all(&dir).unwrap();
        let v = json!({"schema": 1, "decision": "accepted", "at": "2026-12-13T11:00:00Z",
            "applied": {"message_id": "msg-1"}});
        fs::write(dir.join(format!("{id}.json")), format!("{v}\n")).unwrap();
    }

    /// The legacy import of `root` with every write into `ns` failing in SQLite.
    fn import_failing_at(svc: &StateService, root: &Path, ns: &str) -> legacy::Report {
        let sql = |sql: String| {
            svc.store()
                .write(Durability::Full, |w| -> Result<(), StateError> {
                    Ok(w.tx().execute_batch(&sql)?)
                })
                .unwrap();
        };
        sql(format!(
            "CREATE TRIGGER fail BEFORE INSERT ON records WHEN NEW.ns = '{ns}' \
             BEGIN SELECT RAISE(ABORT, 'disk full'); END"
        ));
        let report = legacy::import(root, svc.store());
        sql("DROP TRIGGER fail".into());
        report
    }

    /// Row D8: an import that stopped at the decisions leaves a decided proposal's file beside its
    /// decision's. No sweep and no event takes it (it would read open and be applied twice); it is
    /// counted once, logged once, and the next start's import records both.
    #[test]
    fn a_proposal_whose_decision_was_not_imported_never_reads_open() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let bytes = proposal("prop-old", "2026-12-13T10:00:00Z");
        let path = spool(t.path(), Kind::Proposal, "prop-old", &bytes);
        older_decision(t.path(), "prop-old");
        spool(
            t.path(),
            Kind::Proposal,
            "prop-new",
            &proposal("prop-new", "x"),
        );
        assert!(import_failing_at(&svc, t.path(), DECISIONS_NS)
            .stopped
            .is_some());

        let first = work(|| {
            let out = sweep_with(&svc, t.path());
            assert_eq!((out.ingested, out.unreadable), (1, 1), "{out:?}");
        });
        assert_eq!(first, (2, 1), "both read, one line");
        let detail = json!({"proposal_id": "prop-old"});
        let again = work(|| {
            let out = on_event(&svc, t.path(), "proposal.written", Some(&detail));
            assert!(matches!(out[0].2, Taken::Unreadable(_)), "{out:?}");
            assert_eq!(sweep_with(&svc, t.path()).unreadable, 1);
        });
        assert_eq!(again, (0, 0), "neither read nor told again");
        assert_eq!(unreadable(t.path()), 1);
        assert_eq!(stored(&svc, Kind::Proposal, "prop-old"), None);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(stored(&svc, Kind::Proposal, "prop-new").is_some());

        let r = legacy::import(t.path(), svc.store());
        assert_eq!((r.kept, r.stopped), (vec![], None));
        assert_eq!(
            stored(&svc, Kind::Proposal, "prop-old"),
            Some(("decided".to_string(), bytes))
        );
    }

    /// Row D8: after an import that stopped, the files that stood are taken and none is unlinked,
    /// by a sweep or by an event, nor read again; one the agent writes since is its own.
    #[test]
    fn a_file_the_import_left_is_taken_and_never_unlinked() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        for id in ["prop-1", "prop-2"] {
            spool(
                t.path(),
                Kind::Proposal,
                id,
                &proposal(id, "2026-12-13T10:00:00Z"),
            );
        }
        spool(
            t.path(),
            Kind::Task,
            "task-1",
            &task("task-1", "done", None),
        );
        spool(
            t.path(),
            Kind::Task,
            "task-2",
            &task("task-2", RUNNING, None),
        );
        let r = import_failing_at(&svc, t.path(), PROPOSALS_NS);
        assert!(r.stopped.is_some() && r.leaves_spool_files());
        keep_standing(t.path());

        let detail = json!({"proposal_id": "prop-1", "task_id": "task-1"});
        let out = on_event(&svc, t.path(), "task.done", Some(&detail));
        assert!(
            out.iter().all(|(_, _, t)| matches!(t, Taken::Ingested(_))),
            "{out:?}"
        );
        let out = sweep_with(&svc, t.path());
        assert_eq!((out.ingested, out.stays, out.running), (1, 2, 1), "{out:?}");
        let (reads, _) = work(|| {
            let out = sweep_with(&svc, t.path());
            assert_eq!((out.stays, out.ingested + out.repeated), (3, 0), "{out:?}");
            let out = on_event(&svc, t.path(), "task.done", Some(&detail));
            assert!(out.iter().all(|(_, _, t)| *t == Taken::Stays), "{out:?}");
        });
        assert_eq!(reads, 0, "taken once");
        assert_eq!(unreadable(t.path()), 0);
        assert_eq!(
            files(t.path(), Kind::Proposal),
            ["prop-1.json", "prop-2.json"]
        );
        for (kind, id) in [
            (Kind::Proposal, "prop-1"),
            (Kind::Proposal, "prop-2"),
            (Kind::Task, "task-1"),
        ] {
            assert!(stored(&svc, kind, id).is_some(), "{id}");
        }

        // what the agent writes in this run: a new file, and a task it finished
        spool(t.path(), Kind::Proposal, "prop-3", &proposal("prop-3", "x"));
        spool(
            t.path(),
            Kind::Task,
            "task-2",
            &task("task-2", "failed", None),
        );
        assert_eq!(sweep_with(&svc, t.path()).ingested, 2);
        assert_eq!(
            files(t.path(), Kind::Proposal),
            ["prop-1.json", "prop-2.json"]
        );
        assert_eq!(files(t.path(), Kind::Task), ["task-1.json"]);

        // the next start's import keeps them where a revert finds them
        let r = legacy::import(t.path(), svc.store());
        assert_eq!(
            (
                r.of(legacy::Kind::Proposal).moved,
                r.of(legacy::Kind::Task).moved
            ),
            (2, 1)
        );
        assert!(!r.leaves_spool_files());
    }

    /// G13 (4): every terminal task event hands its task over, `task.done` its proposal first;
    /// failed and orphaned tasks (an orphan is marked `failed`) are ingested in their state.
    #[test]
    fn terminal_task_events_hand_their_tasks_over() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        spool(t.path(), Kind::Proposal, "prop-t", &proposal("prop-t", "x"));
        spool(
            t.path(),
            Kind::Task,
            "task-done",
            &task("task-done", "done", Some("prop-t")),
        );
        spool(
            t.path(),
            Kind::Task,
            "task-f",
            &task("task-f", "failed", None),
        );
        spool(
            t.path(),
            Kind::Task,
            "task-o",
            &task("task-o", "failed", None),
        );
        spool(
            t.path(),
            Kind::Task,
            "task-r",
            &task("task-r", "refused", None),
        );

        let done = json!({"task_id": "task-done", "kind": "diagnose", "proposal_id": "prop-t"});
        let out = on_event(&svc, t.path(), "task.done", Some(&done));
        let order: Vec<(Kind, &str)> = out.iter().map(|(k, id, _)| (*k, id.as_str())).collect();
        assert_eq!(
            order,
            [(Kind::Proposal, "prop-t"), (Kind::Task, "task-done")]
        );
        assert!(out.iter().all(|(_, _, t)| matches!(t, Taken::Ingested(_))));
        for (kind, id) in [
            ("task.failed", "task-f"),
            ("task.orphaned", "task-o"),
            ("task.refused", "task-r"),
        ] {
            let out = on_event(&svc, t.path(), kind, Some(&json!({"task_id": id})));
            assert!(
                matches!(out.as_slice(), [(Kind::Task, _, Taken::Ingested(_))]),
                "{kind}: {out:?}"
            );
        }
        assert_eq!(stored(&svc, Kind::Proposal, "prop-t").unwrap().0, UNDECIDED);
        for (id, state) in [
            ("task-done", "done"),
            ("task-f", "failed"),
            ("task-o", "failed"),
            ("task-r", "refused"),
        ] {
            let (s, body) = stored(&svc, Kind::Task, id).unwrap();
            assert_eq!(s, state, "{id}");
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["id"], id);
        }
        assert!(files(t.path(), Kind::Task).is_empty());
        assert!(files(t.path(), Kind::Proposal).is_empty());
    }

    /// G13 (4), §2.4 rule 3: a `running` task stays in `tasks/`, on its event and on a sweep; once
    /// the agent rewrote it finished, the next sweep takes it.
    #[test]
    fn a_running_task_stays() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let path = spool(
            t.path(),
            Kind::Task,
            "task-1",
            &task("task-1", RUNNING, None),
        );
        let out = on_event(
            &svc,
            t.path(),
            "task.orphaned",
            Some(&json!({"task_id": "task-1"})),
        );
        assert!(
            matches!(out.as_slice(), [(_, _, Taken::Running)]),
            "{out:?}"
        );
        let swept = sweep_with(&svc, t.path());
        assert_eq!((swept.running, swept.ingested), (1, 0));
        let again = work(|| assert_eq!(sweep_with(&svc, t.path()), swept));
        assert_eq!(again, (0, 0), "unchanged: its fstat only");
        assert!(path.exists());
        assert_eq!(stored(&svc, Kind::Task, "task-1"), None);
        assert_eq!(unreadable(t.path()), 0, "a running task is not unreadable");

        spool(
            t.path(),
            Kind::Task,
            "task-1",
            &task("task-1", "done", None),
        );
        let swept = sweep_with(&svc, t.path());
        assert_eq!((swept.running, swept.ingested), (0, 1));
        assert!(!path.exists());
        assert_eq!(stored(&svc, Kind::Task, "task-1").unwrap().0, "done");
    }

    /// G13 (4): the start-up sweep after a kill between the agent's write and the ingest takes the
    /// file; a kill between the commit and the unlink repeats harmlessly (the record unchanged).
    #[test]
    fn the_start_sweep_takes_what_a_kill_left() {
        let t = tempfile::tempdir().unwrap();
        // the first run: the agent wrote two files, then 111d was killed before either event
        {
            let svc = service(t.path());
            spool(t.path(), Kind::Proposal, "prop-k", &proposal("prop-k", "x"));
            spool(
                t.path(),
                Kind::Task,
                "task-k",
                &task("task-k", "done", None),
            );
            // and one whose ingest committed before the kill, its file still there
            let bytes = proposal("prop-c", "x");
            assert!(svc
                .ingest(PROPOSALS_NS, "prop-c", UNDECIDED, &bytes)
                .unwrap()
                .is_some());
            spool(t.path(), Kind::Proposal, "prop-c", &bytes);
        }
        // the next start, a new handle on the same root
        let svc = service(t.path());
        let before = svc.get(PROPOSALS_NS, "prop-c").unwrap().unwrap().seq;
        let swept = sweep_with(&svc, t.path());
        assert_eq!(
            swept,
            Swept {
                ingested: 2,
                repeated: 1,
                ..Swept::default()
            }
        );
        assert!(files(t.path(), Kind::Proposal).is_empty());
        assert!(files(t.path(), Kind::Task).is_empty());
        assert!(stored(&svc, Kind::Proposal, "prop-k").is_some());
        assert!(stored(&svc, Kind::Task, "task-k").is_some());
        assert_eq!(
            svc.get(PROPOSALS_NS, "prop-c").unwrap().unwrap().seq,
            before,
            "the repeat wrote nothing"
        );
    }

    /// G13 (4): a `.tmp-` file is never ingested (nor counted), and no other name is a spool file.
    #[test]
    fn a_tmp_file_is_never_ingested() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let dir = t.path().join(PROPOSALS_DIR);
        fs::create_dir_all(&dir).unwrap();
        let names = [
            ".tmp-prop-x",
            ".tmp-prop-x.json",
            "prop-x.json.tmp",
            "prop.x.json",
            "prop-x.JSON",
            "README",
        ];
        for name in names {
            fs::write(dir.join(name), proposal("prop-x", "x")).unwrap();
        }
        assert_eq!(spool_id(OsStr::new(".tmp-prop-x.json")), None);
        assert_eq!(spool_id(OsStr::new("prop-x.json")), Some("prop-x"));
        let swept = sweep_with(&svc, t.path());
        assert_eq!(swept, Swept::default());
        assert_eq!(files(t.path(), Kind::Proposal).len(), names.len());
        assert_eq!(stored(&svc, Kind::Proposal, "prop-x"), None);
        assert_eq!(unreadable(t.path()), 0);
        assert!(
            !db_path(t.path()).exists(),
            "nothing to take opened nothing"
        );
    }

    /// G13 (4), §2.4 rule 4: a file that does not parse is never ingested and never deleted, and
    /// is counted; once the agent replaced it, the next sweep takes it and the count drops.
    #[test]
    fn an_unparsable_file_stays_and_is_counted() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let p = |id: &str, bytes: &[u8]| spool(t.path(), Kind::Proposal, id, bytes);
        p("prop-garbage", b"{oops");
        p("prop-misnamed", &proposal("prop-other", "x"));
        p(
            "prop-array",
            br#"["prop-array", null, null, "chat", "t", "b", "x"]"#,
        );
        p("prop-short", br#"{"id": "prop-short", "kind": "chat"}"#);
        p(
            "prop-trailing",
            &[proposal("prop-trailing", "x"), b" {}".to_vec()].concat(),
        );
        let mut big = proposal("prop-big", "x");
        big.truncate(big.len() - 1);
        big.extend_from_slice(format!(", \"pad\": \"{}\"}}", "p".repeat(1 << 20)).as_bytes());
        p("prop-big", &big);
        // a link to a good file is never followed
        let good = t.path().join("elsewhere.json");
        fs::write(&good, proposal("prop-link", "x")).unwrap();
        symlink(&good, t.path().join(PROPOSALS_DIR).join("prop-link.json")).unwrap();
        // a task in a state this release does not know, and one with no state
        spool(
            t.path(),
            Kind::Task,
            "task-new",
            &task("task-new", "paused", None),
        );
        spool(t.path(), Kind::Task, "task-bare", br#"{"id": "task-bare"}"#);
        let before = [files(t.path(), Kind::Proposal), files(t.path(), Kind::Task)];

        let swept = sweep_with(&svc, t.path());
        assert_eq!(
            swept,
            Swept {
                unreadable: 9,
                ..Swept::default()
            }
        );
        assert_eq!(unreadable(t.path()), 9);
        assert_eq!(
            [files(t.path(), Kind::Proposal), files(t.path(), Kind::Task)],
            before,
            "never deleted"
        );
        assert!(
            !db_path(t.path()).exists(),
            "nothing ingested: the store never opened"
        );
        // an event naming one does not count it twice
        on_event(
            &svc,
            t.path(),
            "proposal.written",
            Some(&json!({"proposal_id": "prop-garbage"})),
        );
        assert_eq!(unreadable(t.path()), 9);

        // the agent rewrote one whole; another went away
        p("prop-garbage", &proposal("prop-garbage", "x"));
        fs::remove_file(t.path().join(PROPOSALS_DIR).join("prop-short.json")).unwrap();
        let out = on_event(
            &svc,
            t.path(),
            "proposal.written",
            Some(&json!({"proposal_id": "prop-garbage"})),
        );
        assert!(
            matches!(out.as_slice(), [(_, _, Taken::Ingested(_))]),
            "{out:?}"
        );
        assert_eq!(unreadable(t.path()), 8);
        let swept = sweep_with(&svc, t.path());
        assert_eq!(swept.unreadable, 7);
        assert_eq!(unreadable(t.path()), 7);
        assert!(good.exists());
    }

    /// §2.4 rule 4: a proposal of a kind outside the contract's is no proposal a route shows or
    /// decides: never ingested (it would stay undecided in the store for good), never deleted,
    /// counted; every kind of the contract is taken.
    #[test]
    fn a_proposal_of_an_unknown_kind_stays_and_is_counted() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let of = |id: &str, kind: &str| {
            let mut v: Value = serde_json::from_slice(&proposal(id, "x")).unwrap();
            v["kind"] = json!(kind);
            spool(
                t.path(),
                Kind::Proposal,
                id,
                &serde_json::to_vec(&v).unwrap(),
            )
        };
        for kind in KINDS {
            of(&format!("prop-{kind}"), kind);
        }
        let unknown = of("prop-new", "a-later-kind");
        let detail = json!({"proposal_id": "prop-new"});
        let out = on_event(&svc, t.path(), "proposal.written", Some(&detail));
        assert!(
            matches!(out.as_slice(), [(_, _, Taken::Unreadable(_))]),
            "{out:?}"
        );
        let swept = sweep_with(&svc, t.path());
        assert_eq!((swept.ingested, swept.unreadable), (KINDS.len() as u64, 1));
        assert!(unknown.exists());
        assert_eq!(stored(&svc, Kind::Proposal, "prop-new"), None);
        assert_eq!(unreadable(t.path()), 1);
    }

    /// The bound on a sweep's work: with [`MAX_REMEMBERED`] files left it opens no other and logs
    /// one line for them all; an unchanged spool costs no read and no line. The files past it are
    /// counted, a valid one among them is taken on its event, or by a sweep once there is room.
    #[test]
    fn a_sweep_past_the_remembered_files_reads_and_logs_no_more() {
        const PAST: u64 = 50;
        let max = MAX_REMEMBERED as u64;
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let junk = |n: u64| format!("prop-junk-{n}");
        for n in 0..max + PAST {
            spool(t.path(), Kind::Proposal, &junk(n), b"{oops");
        }
        let left = Swept {
            unreadable: max + PAST,
            ..Swept::default()
        };
        let first = work(|| assert_eq!(sweep_with(&svc, t.path()), left));
        assert_eq!(
            first,
            (max, max + 1),
            "each once, and one line for the rest"
        );
        let again = work(|| assert_eq!(sweep_with(&svc, t.path()), left));
        assert_eq!(again, (0, 0));
        assert_eq!(unreadable(t.path()), max + PAST);

        let past = {
            let spool = spool_of(t.path());
            let seen = lock(&spool.seen);
            let mut past =
                (0..max + PAST).filter(|n| seen.known(Kind::Proposal, &junk(*n)).is_none());
            [past.next().unwrap(), past.next().unwrap()].map(junk)
        };
        let event = |id: &str| {
            let detail = json!({ "proposal_id": id });
            on_event(&svc, t.path(), "proposal.written", Some(&detail))
        };
        // an event naming one past the bound adds no line, and takes it once it is whole
        let named = work(|| {
            let out = event(&past[0]);
            assert!(matches!(out.as_slice(), [(_, _, Taken::Unreadable(_))]));
        });
        assert_eq!(named, (1, 0));
        for id in &past {
            spool(t.path(), Kind::Proposal, id, &proposal(id, "x"));
        }
        let out = event(&past[0]);
        assert!(matches!(out.as_slice(), [(_, _, Taken::Ingested(_))]));
        assert_eq!(sweep_with(&svc, t.path()).ingested, 0, "none was opened");
        // the junk gone, a sweep takes the other; what is left then is remembered anew
        for n in (0..max + PAST).map(junk).filter(|id| !past.contains(id)) {
            fs::remove_file(Kind::Proposal.path(t.path(), &n)).unwrap();
        }
        spool(t.path(), Kind::Proposal, "prop-late", b"{oops");
        let swept = sweep_with(&svc, t.path());
        assert_eq!((swept.ingested, swept.unreadable), (1, 1));
        assert!(stored(&svc, Kind::Proposal, &past[1]).is_some());
        assert_eq!(unreadable(t.path()), 1);
        let again = work(|| assert_eq!(sweep_with(&svc, t.path()).unreadable, 1));
        assert_eq!(again, (0, 0));
    }

    /// G13 (4): a missed event is made good at the resubscription's sweep whatever its time: a
    /// proposal from long before this daemon started, its event never seen.
    #[test]
    fn a_missed_event_is_taken_at_the_resubscription() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        spool(
            t.path(),
            Kind::Proposal,
            "prop-old",
            &proposal("prop-old", "2001-01-01T00:00:00Z"),
        );
        spool(
            t.path(),
            Kind::Task,
            "task-old",
            &task("task-old", "failed", None),
        );
        let swept = sweep_with(&svc, t.path());
        assert_eq!(swept.ingested, 2);
        assert!(stored(&svc, Kind::Proposal, "prop-old").is_some());
        assert!(stored(&svc, Kind::Task, "task-old").is_some());
    }

    /// G13 (4): a file seeded with no agent running (`6-transport/verify/bridge.sh`) is in the
    /// store once the sweep the proposals routes run before answering has run.
    #[test]
    fn a_seeded_file_is_in_the_store_before_the_proposals_routes_answer() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let bytes = proposal("prop-seeded", "2026-12-13T10:00:00Z");
        spool(t.path(), Kind::Proposal, "prop-seeded", &bytes);
        assert_eq!(stored(&svc, Kind::Proposal, "prop-seeded"), None);
        sweep_with(&svc, t.path());
        assert_eq!(
            stored(&svc, Kind::Proposal, "prop-seeded"),
            Some((UNDECIDED.to_string(), bytes))
        );
    }

    /// G13 (15), §4.5: the spool is written whatever the class's state: `full` stops a `put`, not
    /// an ingest.
    #[test]
    fn a_full_class_still_ingests() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        svc.set_full(Class::Agent, true);
        assert!(matches!(
            svc.put("agent/conversations", "c", "chat", b"{}"),
            Err(ServiceError::Full(Class::Agent))
        ));
        spool(t.path(), Kind::Proposal, "prop-f", &proposal("prop-f", "x"));
        spool(
            t.path(),
            Kind::Task,
            "task-f",
            &task("task-f", "done", Some("prop-f")),
        );
        let out = on_event(
            &svc,
            t.path(),
            "task.done",
            Some(&json!({"task_id": "task-f", "proposal_id": "prop-f"})),
        );
        assert_eq!(out.len(), 2);
        assert!(
            out.iter().all(|(_, _, t)| matches!(t, Taken::Ingested(_))),
            "{out:?}"
        );
        spool(t.path(), Kind::Proposal, "prop-g", &proposal("prop-g", "x"));
        assert_eq!(sweep_with(&svc, t.path()).ingested, 1);
        assert!(svc.is_full(Class::Agent));
        assert!(files(t.path(), Kind::Proposal).is_empty());
    }

    /// G13 (16), §2.2 rule 8: with the store unavailable nothing is ingested and the files stay:
    /// closed for the run (no key), nothing is even read; an open that fails (here `node/` is a
    /// file) ends the sweep at its first file.
    #[test]
    fn the_files_stay_while_the_store_is_unavailable() {
        let t = tempfile::tempdir().unwrap();
        let p = spool(t.path(), Kind::Proposal, "prop-u", &proposal("prop-u", "x"));
        spool(
            t.path(),
            Kind::Task,
            "task-u",
            &task("task-u", "done", None),
        );
        spool(t.path(), Kind::Proposal, "prop-bad", b"{oops");

        let nokey = StateService::of(Arc::new(NodeState::without_key(t.path(), "no identity")));
        let swept = sweep_with(&nokey, t.path());
        assert_eq!(
            swept,
            Swept {
                store_failed: true,
                ..Swept::default()
            }
        );
        let out = on_event(
            &nokey,
            t.path(),
            "proposal.written",
            Some(&json!({"proposal_id": "prop-u"})),
        );
        assert!(out.is_empty());
        assert_eq!(unreadable(t.path()), 0, "nothing was read");

        // a store whose open fails for this use: `node/` is not a directory
        fs::write(t.path().join(super::super::DIR), b"").unwrap();
        let broken = service(t.path());
        let out = on_event(
            &broken,
            t.path(),
            "proposal.written",
            Some(&json!({"proposal_id": "prop-u"})),
        );
        assert!(
            matches!(out.as_slice(), [(_, _, Taken::Kept(_))]),
            "{out:?}"
        );
        let swept = sweep_with(&broken, t.path());
        assert!(swept.store_failed);
        assert_eq!(swept.ingested + swept.repeated, 0);
        assert!(p.exists());
        assert_eq!(files(t.path(), Kind::Task), ["task-u.json"]);
        assert_eq!(files(t.path(), Kind::Proposal).len(), 2);

        // the store back: everything is taken
        fs::remove_file(t.path().join(super::super::DIR)).unwrap();
        let svc = service(t.path());
        let swept = sweep_with(&svc, t.path());
        assert_eq!((swept.ingested, swept.unreadable), (2, 1));
        assert_eq!(files(t.path(), Kind::Proposal), ["prop-bad.json"]);
    }

    /// Never adds a write while the spool is empty: a sweep of an empty (or absent) spool, and an
    /// event whose file is gone, open nothing.
    #[test]
    fn an_empty_spool_opens_nothing() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        assert_eq!(sweep_with(&svc, t.path()), Swept::default());
        fs::create_dir_all(t.path().join(PROPOSALS_DIR)).unwrap();
        fs::create_dir_all(t.path().join(TASKS_DIR)).unwrap();
        assert_eq!(sweep_with(&svc, t.path()), Swept::default());
        let out = on_event(
            &svc,
            t.path(),
            "task.done",
            Some(&json!({"task_id": "task-z", "proposal_id": "prop-z"})),
        );
        assert!(out.iter().all(|(_, _, t)| *t == Taken::Absent), "{out:?}");
        assert!(!svc.store().is_open());
        assert!(!db_path(t.path()).exists());
    }

    /// The unlink removes only the file that was read: one renamed over it after the read stays.
    #[test]
    fn only_the_file_that_was_read_is_unlinked() {
        let t = tempfile::tempdir().unwrap();
        let path = spool(t.path(), Kind::Proposal, "prop-r", &proposal("prop-r", "x"));
        let read = Stamp::of(&fs::metadata(&path).unwrap());
        // the agent renames a new file over it (a new inode)
        spool(t.path(), Kind::Proposal, "prop-r", &proposal("prop-r", "y"));
        unlink_read(&path, read);
        assert!(path.exists());
        unlink_read(&path, Stamp::of(&fs::metadata(&path).unwrap()));
        assert!(!path.exists());
    }

    /// A file found unreadable is not read again while it is unchanged (its `fstat` only): a
    /// change in place or a rename over it reads anew.
    #[test]
    fn an_unchanged_unreadable_file_is_not_read_again() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let path = spool(t.path(), Kind::Proposal, "prop-u", b"{oops");
        assert_eq!(sweep_with(&svc, t.path()).unreadable, 1);
        let known = {
            let spool = spool_of(t.path());
            let seen = lock(&spool.seen);
            seen.known(Kind::Proposal, "prop-u")
        };
        assert_eq!(
            known,
            Some(Left {
                running: false,
                stamp: Some(Stamp::of(&fs::metadata(&path).unwrap()))
            })
        );
        let unchanged = Taken::Unreadable(Unreadable(UNCHANGED.into()));
        let none = BTreeMap::new();
        assert_eq!(
            take(&svc, t.path(), Kind::Proposal, "prop-u", known, &none).0,
            unchanged
        );
        assert_eq!(sweep_with(&svc, t.path()).unreadable, 1);
        assert_eq!(unreadable(t.path()), 1);
        // changed in place: read again (still not JSON)
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b" more")
            .unwrap();
        let (taken, _) = take(&svc, t.path(), Kind::Proposal, "prop-u", known, &none);
        assert!(
            matches!(&taken, Taken::Unreadable(why) if why.0 != UNCHANGED),
            "{taken:?}"
        );
        // replaced whole by the agent: taken at the next sweep
        spool(t.path(), Kind::Proposal, "prop-u", &proposal("prop-u", "x"));
        assert_eq!(sweep_with(&svc, t.path()).ingested, 1);
        assert_eq!(unreadable(t.path()), 0);
    }

    /// The cost of a take (§2.8: the WAL a `FULL` ingest writes; a sweep's time): printed, not
    /// asserted. `cargo test -p node111 --lib state::spool::tests::measure -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn measure_a_take() {
        use super::super::companion;
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path());
        let wal = || {
            fs::metadata(companion(&db_path(t.path()), "-wal"))
                .map(|m| m.len())
                .unwrap_or(0)
        };
        let body = |id: &str, n: usize| {
            let mut v: Value = serde_json::from_slice(&proposal(id, "x")).unwrap();
            v["body"] = json!("b".repeat(n));
            serde_json::to_vec(&v).unwrap()
        };
        spool(
            t.path(),
            Kind::Proposal,
            "prop-first",
            &body("prop-first", 2000),
        );
        let start = std::time::Instant::now();
        sweep_with(&svc, t.path());
        println!(
            "measure: the first take (open, migrate, a 2 KB proposal, FULL): {:?}, WAL {} B",
            start.elapsed(),
            wal()
        );
        svc.store().on_pass();
        svc.store().on_pass();
        assert!(!svc.store().is_open());
        spool(
            t.path(),
            Kind::Proposal,
            "prop-next",
            &body("prop-next", 2000),
        );
        let start = std::time::Instant::now();
        sweep_with(&svc, t.path());
        println!(
            "measure: a take on a closed store (open, a 2 KB proposal, FULL): {:?}, WAL {} B",
            start.elapsed(),
            wal()
        );
        let before = wal();
        let detail = json!({"proposal_id": "prop-ev"});
        spool(t.path(), Kind::Proposal, "prop-ev", &body("prop-ev", 2000));
        let start = std::time::Instant::now();
        on_event(&svc, t.path(), "proposal.written", Some(&detail));
        println!(
            "measure: a take on its event, the store open (a 2 KB proposal, FULL): {:?}, WAL +{} B",
            start.elapsed(),
            wal().saturating_sub(before)
        );
        for i in 0..100 {
            let id = format!("prop-{i}");
            spool(t.path(), Kind::Proposal, &id, &body(&id, 2000));
        }
        let start = std::time::Instant::now();
        let swept = sweep_with(&svc, t.path());
        println!(
            "measure: a sweep of 100 proposals of 2 KB: {:?} ({} ingested)",
            start.elapsed(),
            swept.ingested
        );
        let start = std::time::Instant::now();
        sweep_with(&svc, t.path());
        println!("measure: a sweep of the empty spool: {:?}", start.elapsed());
    }
}
