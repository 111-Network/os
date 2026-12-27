//! Layer 8 (`os/8-storage/README.md` §2.5; §3 J7, J8 rows `agent/legacy-v0/` and
//! `state/heal/journal.jsonl`; §2.2 rules 3 and 5; §2.4 rules 2 and 5; §18 G13 (5) and (7); row
//! D8): the legacy import and the J7 ring.
//!
//! **What it takes** (§2.5). The files a release without the node-state store keeps under the
//! agent's directory: every `agent/conversations/<id>.jsonl` (one conversation per file, one
//! OpenAI message per line, in file order), `agent/decisions/<id>.json`,
//! `agent/proposals/<id>.json` and every finished `agent/tasks/<id>.json`; and the J7 ring
//! `state/heal/journal.jsonl` (§3 J7: `heal/` as a `111d`-owned JSONL ring when Layer 9 built
//! before the store). Only a name that is `<id>` (`[A-Za-z0-9_-]{1,128}`) with the kind's suffix
//! is taken: never a temp file (`.tmp-…`), never a link (opened with `O_NOFOLLOW`; a directory in
//! a link's place is never read), never a file that is not a regular one.
//!
//! **How** (§2.5; §2.2 rule 3). One transaction per file, committed `synchronous = FULL`
//! ([`Durability::Full`]: it precedes the file's move), then the file moved to the same name in the
//! same subdirectory of [`LEGACY_DIR`] (the directories 0700), and only if it is still the file
//! that was read (its device and inode) and no file of that name stands there: a move never
//! overwrites.
//! - A **conversation** is merged by line count (R19): its head (`agent/conversations` record,
//!   state [`CONVERSATION_STATE`]) records [`LEGACY_LINES`], the file's lines taken so far (0 on a
//!   head this release's turns wrote); only the lines beyond that count are appended to the stream
//!   `agent/conversations/<id>`, after whatever it holds, and the count raised. So the turns an
//!   older release appended after a revert are kept once, after the turns this release added before
//!   it. Each line is one entry, a message object ([`message_body`]) stored byte for byte; one over
//!   [`STORED_MESSAGE_MAX`] (no `history` window holds it, row D5) is cut the agent's way
//!   ([`cut_to_fit`]), so its head stays in the window. A line that is no message, or is over
//!   [`LINE_MAX`], is counted and not stored. The heads take their `seq` in the order the import
//!   reads the files (their names, sorted); ids order nothing.
//! - A **decision** goes through J9's decision calls, the only writers of `agent/decisions` (row
//!   D3): `decision_begin` with the file's fields, then `decision_complete` with its `applied`, two
//!   `FULL` transactions, unless the file itself is pending (an apply a crash cut short: the record
//!   on disk is the guard, so it stays pending). A pending record with the file's own fields is
//!   that import cut short between the two, completed at the repeat; any other record of the id
//!   stays as it is (idempotent by id).
//! - A **proposal** and a **task** are inserted by id as the spool's ingest does (§2.4 rule 2),
//!   their bodies the files' bytes: a proposal checked as the proposals route parses it (its `kind`
//!   left to the route), in state [`UNDECIDED`]; a task in its own finished state ([`FINISHED`]). A
//!   `running` task stays where it is (the agent marks orphans at its start and the spool takes it
//!   at its terminal event).
//! - **A decided proposal never reads open** (§2.4 rule 5: "the record on disk is the guard"),
//!   wherever the import stops: every decision that reads is recorded before any proposal is, so
//!   the store never takes a proposal ahead of its decision; and a decision's file moves only after
//!   the proposals', never while its proposal's file stands beside it. A decision's file the store
//!   did not take keeps its proposal's here too ([`Why::Decision`]), and the spool and the decision
//!   call leave that proposal alone ([`decision_waits`]). The proposal is set `decided` with its
//!   decision (row D3's note: only a decided proposal can be reclaimed), whichever of the two the
//!   store held first ([`decide_proposal`]).
//! - **The J7 ring**, after the agent's files: its lines in file order in one `FULL` transaction,
//!   each a record `{"ns": "heal/…", "id", "state", "body"}` as J9's `put` takes it (`body` any
//!   JSON value, stored compact): a record the store held before this import is left as it is
//!   (idempotent by namespace and id), a later line of a record this import wrote replaces it
//!   (file order), a line that is no `heal/` record is counted and not stored; then the file is
//!   moved to [`RING_LEGACY`].
//!
//! **Room.** One transaction per file has no bound but the file's size: its rows stand in the WAL
//! and in `state.db` at once, and a disk they fill keeps a WAL that no checkpoint can empty. So a
//! conversation or a ring the free space cannot hold ([`room_for`]) is not begun. A class's `full`
//! (§4.5) is not read here: the budget's pass sets it, in memory, and none has run when the import
//! does; the first one counts what was taken.
//!
//! **Crashes and repeats** (§2.5 "a crash mid-file repeats that file"). A crash before a commit
//! leaves nothing of the file in the store; one after it and before the move leaves the file,
//! whose repeat writes nothing (the ids are there, the head's count covers its lines) and moves it.
//! The moves back are the update guard's (row L4); the deletion once the release is confirmed row
//! D17's.
//!
//! **When a file stays** ([`Report::kept`]: its name and a reason, never its content). The store
//! unavailable (§2.2 rule 8) or an SQLite error: that file and every one after it
//! ([`Report::stopped`]). A file that does not read or parse, a task still running, a damaged head,
//! a conversation's file with fewer lines than were taken from it (another file), one the disk has
//! no room for, a name [`LEGACY_DIR`] already holds: that file. Every reason is met again at the
//! next start.
//!
//! **When it runs** ([`import_at_start`], from `state::start` after the J2 fold and before the
//! spool sweep, T0's order): at every start, since the files come back with a revert. A spool file
//! the agent wrote while `111d` was down is taken the same way (by id, as the spool would, and
//! moved rather than unlinked). After an import that stopped, or kept a proposal's or a task's file
//! ([`Report::leaves_spool_files`]), the spool takes the files that still stand and unlinks none of
//! them until the next start ([`super::spool::keep_standing`]): an older release, reverted to, finds
//! every one.
//!
//! **A decision this release records** on a proposal whose v0 file stands (the kept one, or one the
//! import left) is written beside that file too ([`keep_decision`]), before the action: the update
//! guard moves both back (§13.6 (3)), and the older release reads the proposal decided and applies
//! nothing twice. The import after that finds the record by its id.
//!
//! **Never adds** (§1 rule 2): work at a start with no legacy file beyond one `lstat` and one
//! `readdir` per directory and two `lstat`s for the ring (no store is opened), a timer, a task, a
//! line held over [`LINE_MAX`].

use super::service::{
    stream_of, valid_id, Ops, ServiceError, StateService, DECIDED, DECISIONS_NS, MAX_BODY, PENDING,
    PROPOSALS_NS, SPOOL,
};
use super::{heal, Durability, NodeState, StateError};
use crate::daemon::dashboard::api_v1::relay::{
    CONVERSATIONS_NS, CONVERSATION_STATE, STORED_MESSAGE_MAX,
};
use crate::daemon::fabric::disk_space;
use crate::daemon::DaemonLayout;
use crate::util::fs::{atomic_write, fsync_dir};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The legacy files' place under the node root (§2.5; J8 row `agent/legacy-v0/`): each file moved
/// to the same name in the same subdirectory below it, 0700 as the agent's directory.
pub const LEGACY_DIR: &str = "agent/legacy-v0";
/// The J7 ring under the node root (§3 J7; J8 row `state/heal/journal.jsonl`).
pub const RING: &str = "state/heal/journal.jsonl";
/// Where the ring goes once imported (§2.5): moved back by the update guard's restore (row L4),
/// deleted once the release is confirmed (row D17).
pub const RING_LEGACY: &str = "state/heal/legacy-v0.jsonl";
/// The key of a conversation's head body that counts the lines taken from its file (§2.5; R19).
pub const LEGACY_LINES: &str = "legacy_lines";
/// The largest decision, proposal or task file read: the proposals route's untrusted-file cap
/// (1 MiB), J9's largest body, so a file read fits one record. A larger file is never read.
const FILE_MAX: u64 = MAX_BODY as u64;
/// The longest conversation line held (a default, measured at build): over what an older agent
/// wrote (a tool result of 1 MiB, six times that with every byte escaped; a reply of 4 MiB). A
/// longer line is read past, never held.
const LINE_MAX: usize = 8 << 20;
/// The longest ring line held: one record body (J9's [`MAX_BODY`]) and its names.
const RING_LINE_MAX: usize = MAX_BODY + 4096;
/// What a file's transaction needs beside it, in its sizes ([`room_for`]): measured, 1.1 in the WAL
/// and 1.1 in `state.db`.
const ROOM: u64 = 3;
/// What it needs whatever its size: the WAL's own size between checkpoints (§13.5's 4 MiB).
const WAL_ROOM: u64 = 4 << 20;
/// A proposal's state until its decision completes (§4.4: "never an undecided proposal"): the
/// state the spool's ingest writes (row D6).
pub(crate) const UNDECIDED: &str = "undecided";
/// The tasks' namespace (§2.2 rule 5).
pub(crate) const TASKS_NS: &str = SPOOL[1];
/// The agent's finished task states (`A/src/store.rs` `TaskState`; an orphan is marked `failed`):
/// only a task in one of them is taken (§2.5 "every finished").
pub(crate) const FINISHED: [&str; 3] = ["done", "failed", "refused"];
/// A task the agent still runs: it stays in `agent/tasks/` (§2.4 rule 3).
pub(crate) const RUNNING: &str = "running";
/// What a cut text ends with: the agent's marker (`A/src/chat.rs` `CUT_MARKER`) byte for byte, so
/// the model reads one note whoever cut the text (row D5's note).
const CUT_MARKER: &str = "\n[cut by 111-agent: the rest of this text was too long to keep]";
/// The message roles a conversation's stream holds (row D5's stored-message check).
const ROLES: [&str; 4] = ["user", "assistant", "tool", "system"];
/// A decision record's `decision` (`N/dashboard/api_v1/proposals.rs`).
const DECISIONS: [&str; 2] = ["accepted", "dismissed"];
/// The most kept files [`Report::log`] names; the rest are counted.
const LOG_NAMES: usize = 8;

/// The four kinds of legacy agent file (§2.5), in the order the import reads them: the decisions
/// before the proposals they guard (module doc), the conversations last (their size has no bound),
/// so one the store fails on holds back none of the other kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `agent/decisions/<id>.json`.
    Decision,
    /// `agent/proposals/<id>.json`.
    Proposal,
    /// `agent/tasks/<id>.json`.
    Task,
    /// `agent/conversations/<id>.jsonl`.
    Conversation,
}

impl Kind {
    /// The kinds in the order the import reads them.
    pub const ALL: [Kind; 4] = [
        Kind::Decision,
        Kind::Proposal,
        Kind::Task,
        Kind::Conversation,
    ];

    /// The subdirectory of `agent/` (and of [`LEGACY_DIR`]).
    pub fn sub(self) -> &'static str {
        match self {
            Kind::Conversation => "conversations",
            Kind::Decision => "decisions",
            Kind::Proposal => "proposals",
            Kind::Task => "tasks",
        }
    }

    /// `<id>`'s file under the node root, and its legacy place.
    fn places(self, id: &str) -> (String, String) {
        let name = format!("{}/{id}{}", self.sub(), self.suffix());
        (format!("agent/{name}"), format!("{LEGACY_DIR}/{name}"))
    }

    /// `<root>/agent/<sub>`.
    pub fn dir(self, root: &Path) -> PathBuf {
        root.join("agent").join(self.sub())
    }

    /// `<root>/agent/legacy-v0/<sub>`.
    pub fn legacy_dir(self, root: &Path) -> PathBuf {
        root.join(LEGACY_DIR).join(self.sub())
    }

    /// The file name's suffix after the id.
    fn suffix(self) -> &'static str {
        match self {
            Kind::Conversation => ".jsonl",
            _ => ".json",
        }
    }

    /// The id a directory entry names, when it is `<id><suffix>` with a valid id.
    fn id_of(self, name: &OsStr) -> Option<String> {
        let id = name.to_str()?.strip_suffix(self.suffix())?;
        valid_id(id).then(|| id.to_string())
    }
}

/// Why a file stays where it is (never its content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// Not a regular file (a link is never followed), too large, or its open or read failed.
    Unreadable(String),
    /// Not JSON, or not the shape its kind has (its `id` not its name included).
    Unparsable(String),
    /// A task the agent still runs (§2.4 rule 3): not a failure.
    Running,
    /// The free space cannot hold its transaction ([`room_for`]): the file waits.
    NoRoom,
    /// The store refused (§2.2 rule 8, or SQLite): this file and every one after it wait.
    Store(String),
    /// The state service refused a name or a body.
    Refused(String),
    /// The conversation's head in the store is not one this file extends.
    Head(&'static str),
    /// A proposal whose decision's file stands with no record in the store ([`decision_waits`]):
    /// it never reads open.
    Decision,
    /// Its legacy place holds a file already, which a move would overwrite: nothing is taken.
    Held,
    /// The records are written and the move failed: the next start's repeat moves it.
    Move(String),
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Why::Unreadable(why) => write!(f, "unreadable: {why}"),
            Why::Unparsable(why) => write!(f, "unparsable: {why}"),
            Why::Running => f.write_str("a running task"),
            Why::NoRoom => f.write_str("the disk has no room to import it"),
            Why::Store(why) => write!(f, "the node-state store refused: {why}"),
            Why::Refused(why) => write!(f, "the state service refused it: {why}"),
            Why::Head(why) => write!(f, "its conversation's head {why}"),
            Why::Decision => f.write_str("its decision's file was not imported"),
            Why::Held => f.write_str("a file of its name was imported before and is still kept"),
            Why::Move(why) => write!(f, "imported, not moved: {why}"),
        }
    }
}

impl From<StateError> for Why {
    fn from(e: StateError) -> Self {
        Why::Store(e.to_string())
    }
}

impl From<ServiceError> for Why {
    fn from(e: ServiceError) -> Self {
        match e {
            ServiceError::State(e) => e.into(),
            other => Why::Refused(other.to_string()),
        }
    }
}

/// One file that stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    /// The file's path under the node root.
    pub path: String,
    /// Why it stays.
    pub why: Why,
}

/// What one kind's files came to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    /// Files whose import wrote something.
    pub imported: u64,
    /// Files whose import found everything there already (a repeat) and wrote nothing.
    pub repeated: u64,
    /// Files moved to their legacy place.
    pub moved: u64,
}

/// What one [`import`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Per kind, in [`Kind::ALL`]'s order.
    kinds: [Tally; 4],
    /// The J7 ring.
    pub ring: Tally,
    /// Conversation lines appended to their streams.
    pub appended: u64,
    /// Ring records written.
    pub records: u64,
    /// Lines taken and not stored (not a message or a record, too long, a message no cut fits).
    pub passed_over: u64,
    /// The files that stay.
    pub kept: Vec<Kept>,
    /// The store error that ended the import: the file it met and every one after it wait.
    pub stopped: Option<String>,
}

impl Report {
    /// One kind's tally.
    pub fn of(&self, kind: Kind) -> Tally {
        self.kinds[kind as usize]
    }

    /// One kind's tally, or the ring's.
    fn tally(&mut self, kind: Option<Kind>) -> &mut Tally {
        match kind {
            Some(k) => &mut self.kinds[k as usize],
            None => &mut self.ring,
        }
    }

    /// Whether a proposal's or a task's file may still stand where the spool takes it: the import
    /// stopped, or kept one (a task the agent still runs is the spool's by §2.4 rule 3).
    pub fn leaves_spool_files(&self) -> bool {
        let spools = [Kind::Proposal, Kind::Task].map(|k| format!("agent/{}/", k.sub()));
        let spooled = |k: &Kept| spools.iter().any(|dir| k.path.starts_with(dir));
        self.stopped.is_some() || (self.kept.iter()).any(|k| k.why != Why::Running && spooled(k))
    }

    /// Whether the import met nothing (no legacy file stood).
    pub fn is_empty(&self) -> bool {
        *self == Report::default()
    }

    /// One stderr line for what was taken, one per kept file (at most [`LOG_NAMES`], then a count;
    /// a running task is not named), one for a stop: names and reasons, never a file's content.
    fn log(&self) {
        let imported = self.kinds.iter().map(|t| t.imported).sum::<u64>() + self.ring.imported;
        let moved = self.kinds.iter().map(|t| t.moved).sum::<u64>() + self.ring.moved;
        if imported > 0 || moved > 0 {
            eprintln!(
                "111 daemon: the legacy import took {} conversations ({} lines), {} decisions, {} \
                 proposals, {} tasks and {} ring records into node/state.db ({} lines were no \
                 record and are not stored); {} files moved under agent/legacy-v0/ and state/heal/",
                self.of(Kind::Conversation).imported,
                self.appended,
                self.of(Kind::Decision).imported,
                self.of(Kind::Proposal).imported,
                self.of(Kind::Task).imported,
                self.records,
                self.passed_over,
                moved,
            );
        }
        let named: Vec<&Kept> = self.kept.iter().filter(|k| k.why != Why::Running).collect();
        for k in named.iter().take(LOG_NAMES) {
            eprintln!("111 daemon: {} stays ({})", k.path, k.why);
        }
        if named.len() > LOG_NAMES {
            eprintln!(
                "111 daemon: {} more legacy files stay",
                named.len() - LOG_NAMES
            );
        }
        if self.stopped.is_some() {
            eprintln!(
                "111 daemon: the legacy import stopped; the files left wait for the next start"
            );
        }
    }
}

/// The legacy import at start (§2.5), from `state::start` after the J2 fold and before the spool
/// sweep (T0's order), into the store `state::start` made current. Whatever happens the start goes
/// on; what stays is logged ([`Report::log`]).
pub fn import_at_start(layout: &DaemonLayout) -> Report {
    let report = super::current().map(|store| import(&layout.root, &store));
    let report = report.unwrap_or_default();
    report.log();
    report
}

/// One import (§2.5) of the legacy files under `root` into `store`: the four agent directories in
/// [`Kind::ALL`]'s order, each file by its sorted name, then the J7 ring. With no legacy file
/// standing nothing is opened or written.
pub fn import(root: &Path, store: &Arc<NodeState>) -> Report {
    Run::new(root, store).all()
}

/// Whether `agent/decisions/<id>.json` stands: one `lstat`. Such a file is a decision of an older
/// release (this one writes there only beside a proposal's file the import left, its record in the
/// store first: [`keep_decision`]), so with no record of `id` the proposal is decided and waits for
/// the next start's import: never ingested, never decided again.
pub fn decision_waits(root: &Path, id: &str) -> bool {
    valid_id(id) && stands(&root.join(Kind::Decision.places(id).0))
}

/// Where an older release looks for the decision of `id`: beside each v0 file of the proposal that
/// stands, the one kept under [`LEGACY_DIR`] and one the import left in the spool.
fn decision_files(root: &Path, id: &str) -> Vec<PathBuf> {
    if !valid_id(id) {
        return Vec::new();
    }
    let ((spooled, kept), (beside, legacy)) =
        (Kind::Proposal.places(id), Kind::Decision.places(id));
    [(spooled, beside), (kept, legacy)]
        .into_iter()
        .filter(|(proposal, _)| stands(&root.join(proposal)))
        .map(|(_, decision)| root.join(decision))
        .collect()
}

/// §13.6 (3): the decision of `id` as the store holds it, written in the v0 shape (`{schema,
/// decision, at, applied?}`, 0600, atomic) beside every v0 file of its proposal; two `lstat`s and
/// nothing more when none stands. An error (names and reasons only) means a revert could read the
/// proposal open: the caller applies nothing then.
pub fn keep_decision(svc: &StateService, id: &str) -> Result<(), String> {
    let root = svc.store().root();
    if decision_files(root, id).is_empty() {
        return Ok(());
    }
    let held = svc.get(DECISIONS_NS, id).map_err(|e| e.to_string())?;
    write_decision(
        root,
        id,
        held.ok_or("the store holds no such decision")?.body,
    )
}

/// [`keep_decision`] for the record `body` of `id`, its transaction not committed yet
/// (`proposals::decide`): with an error the caller rolls it back and drops what was written
/// ([`drop_decision`]).
pub fn write_decision(root: &Path, id: &str, mut body: Vec<u8>) -> Result<(), String> {
    body.push(b'\n');
    for file in decision_files(root, id) {
        write_kept(root, &file, &body).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    Ok(())
}

/// `file` written under its 0700 directories, a link in their place never followed.
fn write_kept(root: &Path, file: &Path, body: &[u8]) -> Result<(), String> {
    let dir = file.parent().unwrap_or(root);
    if dir.starts_with(root.join(LEGACY_DIR)) {
        heal::prepare_dir(&root.join(LEGACY_DIR)).map_err(|e| e.to_string())?;
    }
    heal::prepare_dir(dir).map_err(|e| e.to_string())?;
    atomic_write(file, body, 0o600).map_err(|e| format!("{e:#}"))
}

/// The files [`keep_decision`] wrote removed: before the refused decision's record is
/// (`decision_reopen`; while one stands the record does), or after the transaction of one that
/// applied nothing failed ([`write_decision`]).
pub fn drop_decision(root: &Path, id: &str) -> Result<(), String> {
    for file in decision_files(root, id) {
        match fs::remove_file(&file) {
            // an error with nothing there (no such file, no such directory) removes as much
            Err(e) if fs::symlink_metadata(&file).is_ok() => {
                return Err(format!("{}: {e}", file.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether something stands at the ring's path: two `lstat`s, `state/heal/` a directory (a link in
/// its place is never followed) and the name in it.
fn ring_stands(root: &Path) -> bool {
    fs::symlink_metadata(heal::dir(root)).is_ok_and(|m| m.file_type().is_dir())
        && stands(&root.join(RING))
}

/// Whether anything stands at `path` (one `lstat`; one that fails otherwise counts as standing).
fn stands(path: &Path) -> bool {
    !fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Whether `free` bytes hold one transaction over a file of `len` bytes ([`ROOM`], [`WAL_ROOM`]).
pub(super) fn room_for(len: u64, free: u64) -> bool {
    len.saturating_mul(ROOM).saturating_add(WAL_ROOM) <= free
}

/// A file as it was opened: its device and inode, so the move takes only that file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ident {
    dev: u64,
    ino: u64,
}

/// What one file's import came to: the file it read and whether it wrote anything.
struct Took {
    ident: Ident,
    wrote: bool,
}

/// One import's state.
struct Run<'a> {
    root: &'a Path,
    svc: StateService,
    /// The free bytes of the root's filesystem (`statvfs`; `None` when it does not answer).
    free: fn(&Path) -> Option<u64>,
    /// The decisions whose records are written and whose files wait for the proposals' moves.
    decisions: Vec<(String, Ident)>,
    report: Report,
}

impl<'a> Run<'a> {
    fn new(root: &'a Path, store: &Arc<NodeState>) -> Run<'a> {
        Run {
            root,
            svc: StateService::of(Arc::clone(store)),
            free: |root| disk_space(root).map(|d| d.free),
            decisions: Vec::new(),
            report: Report::default(),
        }
    }

    /// The whole import ([`import`]).
    fn all(mut self) -> Report {
        for kind in Kind::ALL {
            for id in self.scan(kind) {
                self.file(Some(kind), &id);
                if self.report.stopped.is_some() {
                    break;
                }
            }
            self.sync(Some(kind));
            if self.report.stopped.is_some() {
                return self.report;
            }
            if kind == Kind::Proposal {
                self.move_decisions();
            }
        }
        if ring_stands(self.root) {
            self.file(None, "");
            self.sync(None);
        }
        self.report
    }

    /// One `lstat` of the kind's directory and, when it is one, one `readdir`: the ids of the files
    /// named `<id><suffix>`, sorted (the order the import reads them).
    fn scan(&mut self, kind: Kind) -> Vec<String> {
        let dir = kind.dir(self.root);
        let read = fs::symlink_metadata(&dir).and_then(|m| {
            if m.file_type().is_dir() {
                fs::read_dir(&dir)
            } else {
                Err(io::Error::other(
                    "not a directory (a link is never followed)",
                ))
            }
        });
        match read {
            Ok(entries) => {
                let mut ids: Vec<String> = entries
                    .flatten()
                    .filter_map(|e| kind.id_of(&e.file_name()))
                    .collect();
                ids.sort_unstable();
                ids
            }
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    self.report.kept.push(Kept {
                        path: format!("agent/{}/", kind.sub()),
                        why: Why::Unreadable(e.to_string()),
                    });
                }
                Vec::new()
            }
        }
    }

    /// One file of `kind`, or the ring: its records written, then the file moved (§2.5), a
    /// decision's once the proposals' are ([`Run::move_decisions`]).
    fn file(&mut self, kind: Option<Kind>, id: &str) {
        let (src, dst) = match kind {
            Some(k) => k.places(id),
            None => (RING.to_string(), RING_LEGACY.to_string()),
        };
        match self.take(kind, id, &src, &dst) {
            Ok(read) if kind == Some(Kind::Decision) => {
                self.decisions.push((id.to_string(), read));
            }
            Ok(read) => self.move_file(kind, src, &dst, read),
            Err(why) => self.keep(src, why),
        }
    }

    fn keep(&mut self, path: String, why: Why) {
        if let Why::Store(s) = &why {
            self.report.stopped = Some(s.clone());
        }
        self.report.kept.push(Kept { path, why });
    }

    /// The file's records written, unless its legacy place is taken.
    fn take(&mut self, kind: Option<Kind>, id: &str, src: &str, dst: &str) -> Result<Ident, Why> {
        let src = self.root.join(src);
        if fs::symlink_metadata(self.root.join(dst)).is_ok() {
            return Err(Why::Held);
        }
        let took = match kind {
            Some(Kind::Decision) => self.decision(id, &src),
            Some(Kind::Proposal) => self.proposal(id, &src),
            Some(Kind::Task) => self.task(id, &src),
            Some(Kind::Conversation) => self.conversation(id, &src),
            None => self.ring(&src),
        }?;
        let tally = self.report.tally(kind);
        if took.wrote {
            tally.imported += 1;
        } else {
            tally.repeated += 1;
        }
        Ok(took.ident)
    }

    /// The decision files moved, each unless its proposal's file still stands: the proposals route
    /// of a release without the store reads a proposal decided only by the file beside it.
    fn move_decisions(&mut self) {
        for (id, read) in std::mem::take(&mut self.decisions) {
            let (src, dst) = Kind::Decision.places(&id);
            if stands(&self.root.join(Kind::Proposal.places(&id).0)) {
                self.keep(src, Why::Move("its proposal's file stays too".into()));
            } else {
                self.move_file(Some(Kind::Decision), src, &dst, read);
            }
        }
        self.sync(Some(Kind::Decision));
    }

    /// `src` moved to `dst` and counted, or kept with the reason.
    fn move_file(&mut self, kind: Option<Kind>, src: String, dst: &str, read: Ident) {
        match self.rename(kind, &self.root.join(&src), &self.root.join(dst), read) {
            Ok(()) => self.report.tally(kind).moved += 1,
            Err(e) => self.keep(src, Why::Move(e.to_string())),
        }
    }

    /// `src` renamed to `dst`, only while `src` is the file that was read; a kind's two legacy
    /// directories made 0700 first, a link in their place never followed ([`heal::prepare_dir`]).
    fn rename(&self, kind: Option<Kind>, src: &Path, dst: &Path, read: Ident) -> io::Result<()> {
        if let Some(kind) = kind {
            heal::prepare_dir(&self.root.join(LEGACY_DIR))?;
            heal::prepare_dir(&kind.legacy_dir(self.root))?;
        }
        let m = fs::symlink_metadata(src)?;
        if ident(&m) != read {
            return Err(io::Error::other("another file took its name meanwhile"));
        }
        fs::rename(src, dst)
    }

    /// The moves of a kind (or the ring's) made durable, the new names before the old ones' absence
    /// (best effort: a move a crash loses is a file the next start takes again, writing nothing).
    fn sync(&mut self, kind: Option<Kind>) {
        if self.report.tally(kind).moved == 0 {
            return;
        }
        let dirs = match kind {
            Some(k) => vec![
                self.root.join("agent"),
                self.root.join(LEGACY_DIR),
                k.legacy_dir(self.root),
                k.dir(self.root),
            ],
            None => vec![heal::dir(self.root)],
        };
        for dir in dirs {
            let _ = fsync_dir(&dir);
        }
    }

    /// One `FULL` transaction over the file at `src`'s lines, begun only with room for it.
    fn lines(
        &mut self,
        src: &Path,
        cap: usize,
        merge: impl FnOnce(&Ops<'_>, &mut LineReader<File>) -> Result<Merged, Why>,
    ) -> Result<(Took, u64), Why> {
        let (file, meta) = open_regular(src)?;
        if (self.free)(self.root).is_some_and(|free| !room_for(meta.len(), free)) {
            return Err(Why::NoRoom);
        }
        let mut lines = LineReader::new(file, cap);
        let merged = self
            .svc
            .store()
            .write(Durability::Full, |w| merge(&Ops::new(w), &mut lines))?;
        self.report.passed_over += merged.passed_over;
        let took = Took {
            ident: ident(&meta),
            wrote: merged.wrote,
        };
        Ok((took, merged.stored))
    }

    /// A conversation (§2.5; R19).
    fn conversation(&mut self, id: &str, src: &Path) -> Result<Took, Why> {
        let (took, stored) = self.lines(src, LINE_MAX, |ops, lines| {
            merge_conversation(ops, id, lines)
        })?;
        self.report.appended += stored;
        Ok(took)
    }

    /// The J7 ring (§2.5; J7).
    fn ring(&mut self, src: &Path) -> Result<Took, Why> {
        let (took, stored) = self.lines(src, RING_LINE_MAX, merge_ring)?;
        self.report.records += stored;
        Ok(took)
    }

    /// A decision (§2.4 rule 5; J9): begun with the file's fields when the store has no record of
    /// the id, and that begin, made now or before a crash, completed unless the file is pending;
    /// then its proposal, when the store holds one, decided with it.
    fn decision(&mut self, id: &str, src: &Path) -> Result<Took, Why> {
        let (bytes, ident) = read_small(src)?;
        let file = DecisionFile::parse(&bytes)?;
        let held = self.svc.get(DECISIONS_NS, id)?;
        let mut wrote = held.is_none();
        if wrote {
            self.svc
                .decision_begin(id, &Value::Object(file.fields.clone()))?;
        }
        let own = held.is_none_or(|r| r.state == PENDING && file.began(&r.body));
        if own && !file.pending {
            self.svc.decision_complete(id, file.applied.as_ref())?;
            wrote = true;
        }
        wrote |= self
            .svc
            .store()
            .write(Durability::Full, |w| decide_proposal(&Ops::new(w), id))?;
        Ok(Took { ident, wrote })
    }

    /// A proposal (§2.4 rule 2's insert by id), decided in the same transaction when its decision
    /// is; one whose decision's file was not imported stays.
    fn proposal(&mut self, id: &str, src: &Path) -> Result<Took, Why> {
        let (bytes, ident) = read_small(src)?;
        check_proposal(&bytes, id)?;
        if decision_waits(self.root, id) && self.svc.get(DECISIONS_NS, id)?.is_none() {
            return Err(Why::Decision);
        }
        let wrote =
            self.svc
                .store()
                .write(Durability::Full, |w| -> Result<bool, ServiceError> {
                    let ops = Ops::new(w);
                    let new = ops.ingest(PROPOSALS_NS, id, UNDECIDED, &bytes)?.is_some();
                    Ok(decide_proposal(&ops, id)? || new)
                })?;
        Ok(Took { ident, wrote })
    }

    /// A finished task (§2.4 rule 2's insert by id), in its own state; a running one stays.
    fn task(&mut self, id: &str, src: &Path) -> Result<Took, Why> {
        let (bytes, ident) = read_small(src)?;
        let state = check_task(&bytes, id)?;
        let wrote = self.svc.ingest(TASKS_NS, id, state, &bytes)?.is_some();
        Ok(Took { ident, wrote })
    }
}

/// The proposal `id` set `decided` when the store holds it undecided beside a decided decision
/// (§4.4: an undecided proposal is never reclaimed); whether it was.
fn decide_proposal(ops: &Ops<'_>, id: &str) -> Result<bool, ServiceError> {
    let is = |ns: &str, state: &str| -> Result<bool, ServiceError> {
        Ok(ops.get(ns, id)?.is_some_and(|r| r.state == state))
    };
    if is(DECISIONS_NS, DECIDED)? && is(PROPOSALS_NS, UNDECIDED)? {
        ops.set_state(PROPOSALS_NS, id, DECIDED)?;
        return Ok(true);
    }
    Ok(false)
}

/// What one transaction over a file's lines did.
#[derive(Debug, Default)]
struct Merged {
    /// Whether it wrote anything.
    wrote: bool,
    /// Entries appended, or records written.
    stored: u64,
    /// Lines taken and not stored.
    passed_over: u64,
}

/// §2.5's merge by line count, inside the caller's transaction: the lines beyond the head's
/// [`LEGACY_LINES`] appended (a new head put first, a stream lives with its record) and the head
/// put once more with the file's line count; nothing written when no line is new, and no head made
/// for a file with no message in it.
fn merge_conversation(
    ops: &Ops<'_>,
    id: &str,
    lines: &mut LineReader<File>,
) -> Result<Merged, Why> {
    let head = ops.get(CONVERSATIONS_NS, id)?;
    let mut headed = head.is_some();
    let (state, mut fields) = match head {
        Some(h) => match serde_json::from_slice(&h.body) {
            Ok(Value::Object(fields)) => (h.state, fields),
            _ => return Err(Why::Head("is not a JSON object")),
        },
        None => (
            CONVERSATION_STATE.to_string(),
            Map::from_iter([("schema".to_string(), Value::from(1u8))]),
        ),
    };
    let taken = match fields.get(LEGACY_LINES) {
        None => 0,
        Some(v) => v
            .as_u64()
            .ok_or(Why::Head("holds a legacy_lines that is no count"))?,
    };
    let put = |fields: &Map<String, Value>| {
        let body = Value::Object(fields.clone()).to_string();
        ops.put(CONVERSATIONS_NS, id, &state, body.as_bytes())
    };
    let stream = stream_of(CONVERSATIONS_NS, id);
    let mut merged = Merged::default();
    let mut count = 0u64;
    while let Some(line) = lines.next_line()? {
        count += 1;
        if count <= taken {
            continue;
        }
        let Some(body) = line.as_deref().and_then(message_body) else {
            merged.passed_over += 1;
            continue;
        };
        if !headed {
            put(&fields)?;
            headed = true;
        }
        ops.append(&stream, &body)?;
        merged.stored += 1;
    }
    if count < taken {
        return Err(Why::Head("counts more lines than this file holds"));
    }
    if count > taken && headed {
        fields.insert(LEGACY_LINES.into(), Value::from(count));
        put(&fields)?;
        merged.wrote = true;
    }
    Ok(merged)
}

/// The J7 ring's records in file order, inside the caller's transaction: each inserted by
/// namespace and id when the store did not hold it before this import, replaced by a later line
/// of the same record this import wrote; anything else passed over.
fn merge_ring(ops: &Ops<'_>, lines: &mut LineReader<File>) -> Result<Merged, Why> {
    let mut mine: BTreeSet<(String, String)> = BTreeSet::new();
    let mut merged = Merged::default();
    while let Some(line) = lines.next_line()? {
        let Some(rec) = line.as_deref().and_then(RingRecord::parse) else {
            merged.passed_over += 1;
            continue;
        };
        let key = (rec.ns, rec.id);
        let res = if mine.contains(&key) {
            ops.put(&key.0, &key.1, &rec.state, &rec.body).map(Some)
        } else {
            ops.ingest(&key.0, &key.1, &rec.state, &rec.body)
        };
        match res {
            Ok(Some(_)) => {
                merged.stored += 1;
                merged.wrote = true;
                mine.insert(key);
            }
            // in the store before this import: idempotent
            Ok(None) => {}
            Err(ServiceError::State(e)) => return Err(e.into()),
            // a name, a state or a body J9 refuses (the marker's namespace included)
            Err(_) => merged.passed_over += 1,
        }
    }
    Ok(merged)
}

/// One J7 ring line: a `heal/` record as J9's `put` takes it.
struct RingRecord {
    ns: String,
    id: String,
    state: String,
    body: Vec<u8>,
}

impl RingRecord {
    fn parse(line: &[u8]) -> Option<RingRecord> {
        let v: Value = serde_json::from_slice(line).ok()?;
        let text = |key: &str| Some(v.get(key)?.as_str()?.to_string());
        let ns = text("ns").filter(|ns| ns.starts_with("heal/"))?;
        Some(RingRecord {
            ns,
            id: text("id")?,
            state: text("state")?,
            body: v.get("body")?.to_string().into_bytes(),
        })
    }
}

/// A decision file (`{schema, decision, at, applied?}`, `N/dashboard/api_v1/proposals.rs`, Layer
/// 6's applier): its fields without `applied`, its `applied` (`null` read as none), and whether it
/// is pending.
struct DecisionFile {
    fields: Map<String, Value>,
    applied: Option<Value>,
    pending: bool,
}

impl DecisionFile {
    fn parse(bytes: &[u8]) -> Result<DecisionFile, Why> {
        let mut fields: Map<String, Value> = shape(bytes)?;
        let text = |key: &str| fields.get(key).and_then(Value::as_str);
        if !text("decision").is_some_and(|d| DECISIONS.contains(&d)) || text("at").is_none() {
            return Err(Why::Unparsable(
                "not a decision record (`decision` accepted or dismissed, `at`)".into(),
            ));
        }
        let applied = fields.remove("applied").filter(|a| !a.is_null());
        let pending = applied
            .as_ref()
            .is_some_and(|a| a.get("pending") == Some(&Value::Bool(true)));
        Ok(DecisionFile {
            fields,
            applied,
            pending,
        })
    }

    /// Whether `body`, a pending record, is this file's own `decision_begin`: its fields but
    /// `applied` are the file's.
    fn began(&self, body: &[u8]) -> bool {
        let Ok(Value::Object(mut held)) = serde_json::from_slice(body) else {
            return false;
        };
        held.remove("applied");
        held == self.fields
    }
}

/// A proposal as the proposals route parses it (`N/dashboard/api_v1/proposals.rs` `ProposalFile`;
/// extra fields ignored).
#[derive(Deserialize)]
#[allow(dead_code)] // the fields are parsed to check the shape; the bytes are what is stored
struct ProposalShape {
    #[serde(default)]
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

/// A task file's id and state (`A/src/store.rs` `Task`; extra fields ignored).
#[derive(Deserialize)]
struct TaskShape {
    id: String,
    state: String,
}

/// `bytes` as one JSON object of the shape `T` (serde reads a struct from an array too, which no
/// writer of these files writes).
fn shape<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, Why> {
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err(Why::Unparsable("not a JSON object".into()));
    }
    serde_json::from_slice(bytes).map_err(json_why)
}

fn named(found: &str, id: &str) -> Result<(), Why> {
    if found == id {
        Ok(())
    } else {
        Err(Why::Unparsable("its id is not its file name".into()))
    }
}

/// A proposal file checked (§2.4 rule 2): the route's shape, its `id` its name.
fn check_proposal(bytes: &[u8], id: &str) -> Result<(), Why> {
    let p: ProposalShape = shape(bytes)?;
    named(&p.id, id)
}

/// A task file checked: its `id` its name; its state, a finished one ([`Why::Running`] for a
/// running task).
fn check_task(bytes: &[u8], id: &str) -> Result<&'static str, Why> {
    let t: TaskShape = shape(bytes)?;
    named(&t.id, id)?;
    if t.state == RUNNING {
        return Err(Why::Running);
    }
    FINISHED
        .into_iter()
        .find(|s| *s == t.state)
        .ok_or_else(|| Why::Unparsable("a task state this release does not know".into()))
}

/// A parse failure by its kind and place, never the parser's message (it may quote the content).
fn json_why(e: serde_json::Error) -> Why {
    use serde_json::error::Category;
    let what = match e.classify() {
        Category::Io => "unreadable",
        Category::Syntax => "not JSON",
        Category::Eof => "cut short",
        Category::Data => "not the shape its kind has",
    };
    Why::Unparsable(format!("{what} (line {}, column {})", e.line(), e.column()))
}

/// An error reading a file, as the reason it stays.
impl From<io::Error> for Why {
    fn from(e: io::Error) -> Self {
        Why::Unreadable(e.to_string())
    }
}

fn ident(m: &fs::Metadata) -> Ident {
    Ident {
        dev: m.dev(),
        ino: m.ino(),
    }
}

/// The file at `path` opened for reading: a regular file, a link never followed, a FIFO never
/// waited on.
fn open_regular(path: &Path) -> Result<(File, fs::Metadata), Why> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(Why::Unreadable("not a regular file".into()));
    }
    Ok((file, meta))
}

/// A decision, proposal or task file read whole: UTF-8 of at most [`FILE_MAX`] (the size checked
/// before the read, and the read held to one byte past it).
fn read_small(path: &Path) -> Result<(Vec<u8>, Ident), Why> {
    let (file, meta) = open_regular(path)?;
    let too_large = || Why::Unreadable(format!("larger than {FILE_MAX} bytes"));
    if meta.len() > FILE_MAX {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(FILE_MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_MAX {
        return Err(too_large());
    }
    // the parser does not check the strings it skips
    match std::str::from_utf8(&bytes) {
        Ok(_) => Ok((bytes, ident(&meta))),
        Err(_) => Err(Why::Unparsable("not UTF-8".into())),
    }
}

/// A file's lines, in order: each ends at a newline, and a last one without it is a line too (the
/// lines a `str::lines` of the file gives, a trailing `\r` kept).
struct LineReader<R> {
    r: BufReader<R>,
    cap: usize,
}

impl<R: Read> LineReader<R> {
    fn new(r: R, cap: usize) -> LineReader<R> {
        LineReader {
            r: BufReader::with_capacity(64 * 1024, r),
            cap,
        }
    }

    /// The next line without its newline, `None` at the end; `Some(None)` for a line over `cap`
    /// bytes, read past without being held.
    fn next_line(&mut self) -> io::Result<Option<Option<Vec<u8>>>> {
        let mut buf = Some(Vec::new());
        let mut any = false;
        loop {
            let avail = self.r.fill_buf()?;
            if avail.is_empty() {
                return Ok(any.then_some(buf));
            }
            any = true;
            let end = avail.iter().position(|&b| b == b'\n');
            let part = &avail[..end.unwrap_or(avail.len())];
            buf = buf.filter(|b| b.len() + part.len() <= self.cap);
            if let Some(b) = &mut buf {
                b.extend_from_slice(part);
            }
            let used = part.len() + usize::from(end.is_some());
            self.r.consume(used);
            if end.is_some() {
                return Ok(Some(buf));
            }
        }
    }
}

/// A conversation line as its stream entry (§2.3 rule 1: OpenAI message objects): UTF-8, a JSON
/// object whose `role` is a message role (row D5's stored-message check), stored as it was written
/// (surrounding whitespace trimmed); one over [`STORED_MESSAGE_MAX`] cut until it fits
/// ([`cut_to_fit`]). `None` for a line that is no message (one bad byte in a stored entry would
/// empty the whole `history` window), or one no cut fits.
fn message_body(line: &[u8]) -> Option<Vec<u8>> {
    #[derive(Deserialize)]
    struct RoleOnly {
        role: String,
    }
    let text = std::str::from_utf8(line).ok()?.trim_ascii();
    let m: RoleOnly = shape(text.as_bytes()).ok()?;
    if !ROLES.contains(&m.role.as_str()) {
        return None;
    }
    if text.len() <= STORED_MESSAGE_MAX {
        return Some(text.as_bytes().to_vec());
    }
    cut_to_fit(serde_json::from_str(text).ok()?, STORED_MESSAGE_MAX)
}

/// `message` as compact JSON of at most `bound` bytes, cut as the agent cuts one (`A/src/chat.rs`
/// `fit_within`): its longest strings first, each keeping its head and ending with [`CUT_MARKER`];
/// `role`, `type` and the ids that pair a tool result with its call (`id`, `tool_call_id`) never
/// cut. `None` when no cut gets it there.
fn cut_to_fit(mut message: Value, bound: usize) -> Option<Vec<u8>> {
    let mut len = message.to_string().len();
    let marker = escaped_len(CUT_MARKER);
    let mut leaves = Vec::new();
    string_leaves(&mut message, &mut leaves);
    let mut leaves: Vec<(usize, &mut String)> =
        leaves.into_iter().map(|s| (escaped_len(s), s)).collect();
    leaves.sort_by_key(|(was, _)| Reverse(*was));
    for (was, s) in leaves {
        // longest first: once a cut cannot shrink the message, none after can
        if len <= bound || was <= marker {
            break;
        }
        let keep = was.saturating_sub((len - bound).saturating_add(marker));
        s.truncate(head_within(s, keep));
        s.push_str(CUT_MARKER);
        len = len.saturating_sub(was).saturating_add(escaped_len(s));
    }
    Some(message.to_string().into_bytes()).filter(|b| b.len() <= bound)
}

/// Every string of `v` a cut may shorten, in document order: all but the values of `role`, `type`,
/// `id` and `tool_call_id`.
fn string_leaves<'a>(v: &'a mut Value, out: &mut Vec<&'a mut String>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter_mut().for_each(|item| string_leaves(item, out)),
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if !matches!(key.as_str(), "role" | "type" | "id" | "tool_call_id") {
                    string_leaves(item, out);
                }
            }
        }
        _ => {}
    }
}

/// Bytes `c` takes inside a JSON string as serde_json writes it.
fn escaped_char_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\u{08}' | '\u{0c}' | '\n' | '\r' | '\t' => 2,
        '\u{00}'..='\u{1f}' => 6,
        c => c.len_utf8(),
    }
}

/// Bytes `s` takes inside a JSON string, the quotes not counted.
fn escaped_len(s: &str) -> usize {
    s.chars().map(escaped_char_len).sum()
}

/// The byte length of the longest head of `s`, on a char boundary, that takes at most `budget`
/// bytes inside a JSON string.
fn head_within(s: &str, budget: usize) -> usize {
    let mut used = 0usize;
    for (at, c) in s.char_indices() {
        used += escaped_char_len(c);
        if used > budget {
            return at;
        }
    }
    s.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::service::{Record, MAX_LIMIT};
    use mesh111::keys::ModeS;
    use serde_json::json;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use zeroize::Zeroizing;

    fn keys() -> ModeS {
        ModeS::new(Zeroizing::new([8u8; 32]), [0x3c; 32])
    }

    fn store(root: &Path) -> Arc<NodeState> {
        Arc::new(NodeState::new(root, &keys()))
    }

    fn svc(store: &Arc<NodeState>) -> StateService {
        StateService::of(Arc::clone(store))
    }

    fn seed(root: &Path, rel: &str, bytes: &[u8]) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, bytes).unwrap();
    }

    fn append_lines(root: &Path, rel: &str, lines: &[String]) {
        use std::io::Write;
        fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
        let mut f = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(root.join(rel))
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    /// One message line as the older agent wrote it (`serde_json::to_string`, one per line).
    fn msg(role: &str, text: &str) -> String {
        json!({"role": role, "content": text}).to_string()
    }

    fn proposal(id: &str) -> Vec<u8> {
        serde_json::to_vec_pretty(&json!({
            "schema": 1, "id": id, "node_id": null, "task_id": null, "kind": "chat",
            "title": format!("title of {id}"), "body": "a body",
            "created_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap()
    }

    fn decision(decision: &str, applied: Option<Value>) -> Vec<u8> {
        let mut v = json!({"schema": 1, "decision": decision, "at": "2026-01-02T00:00:00Z"});
        if let Some(a) = applied {
            v["applied"] = a;
        }
        format!("{v}\n").into_bytes()
    }

    fn task(id: &str, state: &str) -> Vec<u8> {
        serde_json::to_vec_pretty(&json!({
            "schema": 1, "id": id, "kind": "diagnose", "refs": [], "note": null, "state": state,
            "proposal_id": null, "created_at": "2026-01-01T00:00:00Z", "finished_at": null
        }))
        .unwrap()
    }

    /// A conversation's stream, every entry's bytes in `seq` order.
    fn entries(s: &StateService, id: &str) -> Vec<Vec<u8>> {
        let stream = stream_of(CONVERSATIONS_NS, id);
        let mut out = Vec::new();
        let mut after = None;
        loop {
            let page = s.read_stream(&stream, after, MAX_LIMIT).unwrap();
            out.extend(page.items.into_iter().map(|e| e.body));
            match page.next_after_seq {
                Some(n) => after = Some(n),
                None => return out,
            }
        }
    }

    fn head(s: &StateService, id: &str) -> Record {
        s.get(CONVERSATIONS_NS, id).unwrap().expect("a head")
    }

    fn legacy_lines(s: &StateService, id: &str) -> u64 {
        let v: Value = serde_json::from_slice(&head(s, id).body).unwrap();
        v[LEGACY_LINES].as_u64().expect("legacy_lines")
    }

    fn body(r: &Record) -> Value {
        serde_json::from_slice(&r.body).unwrap()
    }

    /// Release N's turn on a conversation, as row D5 saves one: the head put (an existing one's
    /// state and body kept), then the messages appended, in one transaction.
    fn n_turn(store: &Arc<NodeState>, id: &str, msgs: &[String]) {
        store
            .write(Durability::Normal, |w| -> Result<(), ServiceError> {
                let ops = Ops::new(w);
                let (state, body) = match ops.get(CONVERSATIONS_NS, id)? {
                    Some(h) => (h.state, h.body),
                    None => (CONVERSATION_STATE.to_string(), br#"{"schema":1}"#.to_vec()),
                };
                ops.put(CONVERSATIONS_NS, id, &state, &body)?;
                for m in msgs {
                    ops.append(&stream_of(CONVERSATIONS_NS, id), m.as_bytes())?;
                }
                Ok(())
            })
            .unwrap();
    }

    /// The update guard's restore, faked (row L4's): every file under `agent/legacy-v0/` back to
    /// its place, the ring back to `state/heal/journal.jsonl`.
    fn revert(root: &Path) {
        for kind in Kind::ALL {
            let Ok(rd) = fs::read_dir(kind.legacy_dir(root)) else {
                continue;
            };
            fs::create_dir_all(kind.dir(root)).unwrap();
            for e in rd.flatten() {
                fs::rename(e.path(), kind.dir(root).join(e.file_name())).unwrap();
            }
        }
        if root.join(RING_LEGACY).exists() {
            fs::rename(root.join(RING_LEGACY), root.join(RING)).unwrap();
        }
    }

    /// Every file under `dir`, relative, sorted.
    fn files(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            let Ok(rd) = fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if fs::symlink_metadata(&p).unwrap().is_dir() {
                    stack.push(p);
                } else {
                    out.push(p.strip_prefix(dir).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        out.sort();
        out
    }

    fn mode(p: &Path) -> u32 {
        fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }

    /// Every record and entry the store holds, with its `seq`: what a repeat must leave as it is.
    fn snapshot(store: &Arc<NodeState>) -> Vec<(String, String, i64, Vec<u8>)> {
        store
            .read(|c| -> Result<_, StateError> {
                let mut out = Vec::new();
                let mut st = c.prepare("SELECT ns, id, seq, body FROM records ORDER BY seq")?;
                let rows =
                    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                for r in rows {
                    out.push(r?);
                }
                let mut st = c.prepare("SELECT ns, stream, seq, body FROM entries ORDER BY seq")?;
                let rows =
                    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                for r in rows {
                    out.push(r?);
                }
                Ok(out)
            })
            .unwrap()
    }

    fn kept<'r>(r: &'r Report, path: &str) -> Option<&'r Why> {
        r.kept.iter().find(|k| k.path == path).map(|k| &k.why)
    }

    #[test]
    fn a_start_with_no_legacy_file_opens_and_writes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let st = store(t.path());
        assert!(import(t.path(), &st).is_empty());
        // the agent's directories as the agent makes them, empty, and state/heal/ as the fold does
        for kind in Kind::ALL {
            fs::create_dir_all(kind.dir(t.path())).unwrap();
        }
        fs::create_dir_all(t.path().join("state/heal")).unwrap();
        // a temp file and a name that is no id are not legacy files
        seed(t.path(), "agent/proposals/.tmp-1", b"{}");
        seed(t.path(), "agent/conversations/no id.jsonl", b"{}\n");
        let r = import(t.path(), &st);
        assert!(r.is_empty(), "{r:?}");
        assert!(
            !t.path().join("node").exists(),
            "the store was never opened"
        );
        assert!(!t.path().join(LEGACY_DIR).exists());
        assert!(!st.is_open());
        assert!(t.path().join("agent/conversations/no id.jsonl").exists());
        // nor by a running task, which stays at every start until it ends
        seed(t.path(), "agent/tasks/t-1.json", &task("t-1", "running"));
        let r = import(t.path(), &st);
        assert_eq!(kept(&r, "agent/tasks/t-1.json"), Some(&Why::Running));
        assert!(!st.is_open() && !t.path().join("node").exists());
    }

    #[test]
    fn g13_5_the_v0_files_are_moved_and_their_records_present() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let c1 = [
            msg("user", "hello"),
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call-1",
                "type": "function", "function": {"name": "kb.read", "arguments": "{}"}}]})
            .to_string(),
            json!({"role": "tool", "tool_call_id": "call-1", "content": "kb text"}).to_string(),
            msg("assistant", "the answer"),
        ];
        append_lines(root, "agent/conversations/c-1.jsonl", &[]);
        append_lines(root, "agent/conversations/c-1.jsonl", &c1);
        append_lines(
            root,
            "agent/conversations/c-2.jsonl",
            &[msg("user", "another")],
        );
        seed(root, "agent/proposals/p-open.json", &proposal("p-open"));
        seed(root, "agent/proposals/p-sent.json", &proposal("p-sent"));
        seed(root, "agent/proposals/p-gone.json", &proposal("p-gone"));
        let sent = json!({"message_id": "msg-1"});
        seed(
            root,
            "agent/decisions/p-sent.json",
            &decision("accepted", Some(sent.clone())),
        );
        seed(
            root,
            "agent/decisions/p-gone.json",
            &decision("dismissed", None),
        );
        seed(root, "agent/tasks/t-done.json", &task("t-done", "done"));
        seed(
            root,
            "agent/tasks/t-failed.json",
            &task("t-failed", "failed"),
        );
        seed(root, "agent/tasks/t-run.json", &task("t-run", "running"));
        let before: Vec<(String, Vec<u8>)> = files(&root.join("agent"))
            .into_iter()
            .map(|f| {
                let b = fs::read(root.join("agent").join(&f)).unwrap();
                (f, b)
            })
            .collect();

        let st = store(root);
        let r = import(root, &st);
        let s = svc(&st);

        assert_eq!(r.of(Kind::Conversation).imported, 2, "{r:?}");
        assert_eq!(r.of(Kind::Decision).imported, 2);
        assert_eq!(r.of(Kind::Proposal).imported, 3);
        assert_eq!(r.of(Kind::Task).imported, 2);
        assert_eq!(r.appended, 5);
        assert_eq!(r.stopped, None);
        assert_eq!(kept(&r, "agent/tasks/t-run.json"), Some(&Why::Running));
        assert_eq!(r.kept.len(), 1, "{r:?}");

        // the records: each conversation's lines in file order, byte for byte, under its head
        let e1 = entries(&s, "c-1");
        assert_eq!(
            e1,
            c1.iter().map(|l| l.as_bytes().to_vec()).collect::<Vec<_>>()
        );
        assert_eq!(legacy_lines(&s, "c-1"), 4);
        assert_eq!(head(&s, "c-1").state, CONVERSATION_STATE);
        assert_eq!(body(&head(&s, "c-1"))["schema"], 1);
        assert_eq!(entries(&s, "c-2").len(), 1);
        assert_eq!(legacy_lines(&s, "c-2"), 1);
        // the heads took their seq in the order the files were read
        assert!(head(&s, "c-1").seq < head(&s, "c-2").seq);
        for (id, state) in [
            ("p-open", UNDECIDED),
            ("p-sent", DECIDED),
            ("p-gone", DECIDED),
        ] {
            let p = s.get(PROPOSALS_NS, id).unwrap().expect(id);
            assert_eq!(p.state, state, "{id}");
            assert_eq!(
                p.body,
                proposal(id),
                "a proposal's body is its file's bytes"
            );
        }
        let d = s.get(DECISIONS_NS, "p-sent").unwrap().unwrap();
        assert_eq!(d.state, DECIDED);
        assert_eq!(
            body(&d),
            json!({"schema": 1, "decision": "accepted", "at": "2026-01-02T00:00:00Z",
                "applied": sent})
        );
        let d = s.get(DECISIONS_NS, "p-gone").unwrap().unwrap();
        assert_eq!(d.state, DECIDED);
        assert_eq!(
            body(&d),
            json!({"schema": 1, "decision": "dismissed", "at": "2026-01-02T00:00:00Z"})
        );
        assert!(s.get(DECISIONS_NS, "p-open").unwrap().is_none());
        for (id, state) in [("t-done", "done"), ("t-failed", "failed")] {
            let tk = s.get(TASKS_NS, id).unwrap().expect(id);
            assert_eq!(tk.state, state);
            assert_eq!(tk.body, task(id, state));
        }
        assert!(s.get(TASKS_NS, "t-run").unwrap().is_none());

        // the files: moved to the same name and subdirectory, byte for byte; the running task stays
        for (f, bytes) in &before {
            let moved = root.join(LEGACY_DIR).join(f);
            if f == "tasks/t-run.json" {
                assert!(!moved.exists());
                assert_eq!(&fs::read(root.join("agent").join(f)).unwrap(), bytes);
            } else {
                assert!(!root.join("agent").join(f).exists(), "{f} moved");
                assert_eq!(&fs::read(&moved).unwrap(), bytes, "{f}");
            }
        }
        assert!(files(&Kind::Conversation.dir(root)).is_empty());
        assert_eq!(mode(&root.join(LEGACY_DIR)), 0o700);
        for kind in Kind::ALL {
            assert_eq!(mode(&kind.legacy_dir(root)), 0o700);
        }
        assert_eq!(r.kinds.iter().map(|k| k.moved).sum::<u64>(), 9);
    }

    #[test]
    fn g13_5_n_turns_are_kept_and_n_minus_1_lines_merged_once_through_legacy_lines() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let conv = "agent/conversations/c-1.jsonl";
        let v0 = [
            msg("user", "v0 one"),
            msg("assistant", "v0 two"),
            msg("user", "v0 three"),
        ];
        append_lines(root, conv, &v0);
        seed(root, "agent/proposals/p-open.json", &proposal("p-open"));
        let st = store(root);
        let s = svc(&st);

        // release N's first start
        let r = import(root, &st);
        assert_eq!(r.of(Kind::Conversation).imported, 1);
        assert_eq!(legacy_lines(&s, "c-1"), 3);
        let p_seq = s.get(PROPOSALS_NS, "p-open").unwrap().unwrap().seq;

        // release N adds a turn to the imported conversation
        let n = [msg("user", "N asks"), msg("assistant", "N answers")];
        n_turn(&st, "c-1", &n);

        // a revert: the guard moves the legacy files back; release N-1 appends a turn to the file
        revert(root);
        assert_eq!(files(&root.join(LEGACY_DIR)), Vec::<String>::new());
        let back = [msg("user", "N-1 asks"), msg("assistant", "N-1 answers")];
        append_lines(root, conv, &back);

        // the second update merges it: exactly N-1's new lines, after N's turn
        let r = import(root, &st);
        assert_eq!(r.of(Kind::Conversation).imported, 1, "{r:?}");
        assert_eq!(r.appended, 2);
        assert_eq!(
            r.of(Kind::Proposal).repeated,
            1,
            "the proposal is idempotent by id"
        );
        assert_eq!(s.get(PROPOSALS_NS, "p-open").unwrap().unwrap().seq, p_seq);
        let want: Vec<Vec<u8>> = v0
            .iter()
            .chain(&n)
            .chain(&back)
            .map(|l| l.as_bytes().to_vec())
            .collect();
        assert_eq!(entries(&s, "c-1"), want);
        assert_eq!(legacy_lines(&s, "c-1"), 5);
        assert!(root
            .join(LEGACY_DIR)
            .join("conversations/c-1.jsonl")
            .exists());
        assert!(!root.join(conv).exists());

        // another revert and update with nothing new: nothing taken twice
        revert(root);
        let snap = snapshot(&st);
        let r = import(root, &st);
        assert_eq!(r.of(Kind::Conversation).repeated, 1, "{r:?}");
        assert_eq!(r.appended, 0);
        assert_eq!(snapshot(&st), snap, "a repeat writes nothing");
        assert_eq!(entries(&s, "c-1"), want);
        assert_eq!(r.of(Kind::Conversation).moved, 1);
    }

    #[test]
    fn a_conversation_this_release_started_takes_an_older_release_s_file_after_its_turns() {
        // N-1 continues a conversation only N's store holds: its file starts empty, so every
        // line is new to the store (a head with no legacy_lines counts 0)
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let st = store(root);
        let s = svc(&st);
        let n = [msg("user", "N one"), msg("assistant", "N two")];
        n_turn(&st, "c-n", &n);
        let back = [msg("user", "N-1 one"), msg("assistant", "N-1 two")];
        append_lines(root, "agent/conversations/c-n.jsonl", &back);
        let r = import(root, &st);
        assert_eq!(r.appended, 2, "{r:?}");
        let want: Vec<Vec<u8>> = n
            .iter()
            .chain(&back)
            .map(|l| l.as_bytes().to_vec())
            .collect();
        assert_eq!(entries(&s, "c-n"), want);
        assert_eq!(legacy_lines(&s, "c-n"), 2);
    }

    #[test]
    fn g13_7_the_j7_ring_is_imported_once_and_moved() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let rec = |ns: &str, id: &str, state: &str, body: Value| {
            json!({"ns": ns, "id": id, "state": state, "body": body}).to_string()
        };
        let lines = [
            rec(
                "heal/incidents",
                "inc-1",
                "open",
                json!({"schema": 1, "n": 1}),
            ),
            rec("heal/incidents", "inc-2", "open", json!({"schema": 1})),
            "not a record".to_string(),
            rec(
                "heal/incidents",
                "inc-1",
                "closed",
                json!({"schema": 1, "n": 2}),
            ),
            rec("agent/proposals", "p-1", "undecided", json!({})),
            rec("heal/pruned", "marker", "marker", json!({})),
            rec("heal/ledger", "l-1", "kept", json!("a ledger entry")),
        ];
        append_lines(root, RING, &lines);
        let ring_bytes = fs::read(root.join(RING)).unwrap();
        let st = store(root);
        let s = svc(&st);

        let r = import(root, &st);
        assert_eq!(r.ring.imported, 1, "{r:?}");
        assert_eq!(r.records, 4, "inc-1 twice, inc-2, l-1");
        assert_eq!(
            r.passed_over, 3,
            "a non-record, a non-heal record, the marker"
        );
        // every line's record in heal/, the later line of a record winning
        let inc1 = s.get("heal/incidents", "inc-1").unwrap().unwrap();
        assert_eq!(
            (inc1.state.as_str(), body(&inc1)),
            ("closed", json!({"schema": 1, "n": 2}))
        );
        let inc2 = s.get("heal/incidents", "inc-2").unwrap().unwrap();
        assert_eq!(
            (inc2.state.as_str(), body(&inc2)),
            ("open", json!({"schema": 1}))
        );
        let l1 = s.get("heal/ledger", "l-1").unwrap().unwrap();
        assert_eq!(body(&l1), json!("a ledger entry"));
        assert!(s.get(PROPOSALS_NS, "p-1").unwrap().is_none());
        assert!(s.get("heal/pruned", "marker").unwrap().is_none());
        // the file at state/heal/legacy-v0.jsonl, byte for byte
        assert!(!root.join(RING).exists());
        assert_eq!(fs::read(root.join(RING_LEGACY)).unwrap(), ring_bytes);

        // a second start adds none
        let snap = snapshot(&st);
        assert!(import(root, &st).is_empty());
        assert_eq!(snapshot(&st), snap);
        // nor does the ring moved back (a revert, or a crash before the move)
        revert(root);
        let r = import(root, &st);
        assert_eq!(
            (r.ring.imported, r.ring.repeated, r.ring.moved),
            (0, 1, 1),
            "{r:?}"
        );
        assert_eq!(snapshot(&st), snap);
        assert_eq!(fs::read(root.join(RING_LEGACY)).unwrap(), ring_bytes);
    }

    #[test]
    fn a_crash_after_a_commit_repeats_the_file_and_writes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        append_lines(root, "agent/conversations/c-1.jsonl", &[msg("user", "one")]);
        seed(root, "agent/proposals/p-1.json", &proposal("p-1"));
        seed(
            root,
            "agent/decisions/p-1.json",
            &decision("accepted", None),
        );
        seed(root, "agent/tasks/t-1.json", &task("t-1", "refused"));
        let st = store(root);
        import(root, &st);
        let snap = snapshot(&st);
        // the moves lost: every file back at its place
        revert(root);
        let r = import(root, &st);
        assert_eq!(snapshot(&st), snap, "the repeat writes nothing");
        for kind in Kind::ALL {
            let tally = r.of(kind);
            assert_eq!(
                (tally.imported, tally.repeated, tally.moved),
                (0, 1, 1),
                "{kind:?}"
            );
            assert!(files(&kind.dir(root)).is_empty());
        }
    }

    #[test]
    fn a_crash_mid_file_leaves_nothing_of_it_and_the_repeat_takes_every_line_once() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let conv = "agent/conversations/c-1.jsonl";
        let lines = [msg("user", "one"), msg("assistant", "two")];
        append_lines(root, conv, &lines);
        let st = store(root);
        // the file's transaction ends before its commit, every line of it appended
        let mut run = Run::new(root, &st);
        let cut = run.lines(&root.join(conv), LINE_MAX, |ops, lines| {
            assert_eq!(merge_conversation(ops, "c-1", lines)?.stored, 2);
            Err(Why::Head("cut"))
        });
        assert_eq!(cut.err(), Some(Why::Head("cut")));
        assert_eq!(snapshot(&st), vec![]);
        assert!(root.join(conv).exists());
        import(root, &st);
        let want: Vec<Vec<u8>> = lines.iter().map(|l| l.as_bytes().to_vec()).collect();
        assert_eq!(entries(&svc(&st), "c-1"), want);
        assert_eq!(legacy_lines(&svc(&st), "c-1"), 2);
        assert!(!root.join(conv).exists());
    }

    #[test]
    fn a_file_whose_legacy_place_is_taken_stays_and_overwrites_nothing() {
        // the release a revert put back had no guard that moves the files back: it began new files
        // of the same names beside the ones kept for it
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let conv = "agent/conversations/c-1.jsonl";
        let ring =
            |id: &str| json!({"ns": "heal/x", "id": id, "state": "s", "body": 1}).to_string();
        append_lines(root, conv, &[msg("user", "v0")]);
        append_lines(root, RING, &[ring("a")]);
        let st = store(root);
        import(root, &st);
        let snap = snapshot(&st);
        let kept_conv = fs::read(root.join(LEGACY_DIR).join("conversations/c-1.jsonl")).unwrap();
        let kept_ring = fs::read(root.join(RING_LEGACY)).unwrap();
        append_lines(root, conv, &[msg("user", "again"), msg("user", "more")]);
        append_lines(root, RING, &[ring("b")]);
        let r = import(root, &st);
        assert_eq!(kept(&r, conv), Some(&Why::Held), "{r:?}");
        assert_eq!(kept(&r, RING), Some(&Why::Held));
        assert_eq!(snapshot(&st), snap);
        assert_eq!(
            fs::read(root.join(LEGACY_DIR).join("conversations/c-1.jsonl")).unwrap(),
            kept_conv
        );
        assert_eq!(fs::read(root.join(RING_LEGACY)).unwrap(), kept_ring);
        assert!(root.join(conv).exists() && root.join(RING).exists());
    }

    #[test]
    fn a_conversation_file_with_fewer_lines_than_were_taken_stays() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let conv = "agent/conversations/c-1.jsonl";
        append_lines(root, conv, &[msg("user", "one"), msg("assistant", "two")]);
        let st = store(root);
        import(root, &st);
        fs::remove_dir_all(root.join(LEGACY_DIR)).unwrap();
        append_lines(root, conv, &[msg("user", "another file")]);
        let snap = snapshot(&st);
        let r = import(root, &st);
        assert!(matches!(kept(&r, conv), Some(Why::Head(_))), "{r:?}");
        assert_eq!(snapshot(&st), snap);
        assert!(root.join(conv).exists(), "its line is lost nowhere");
    }

    #[test]
    fn bytes_that_are_not_utf_8_are_never_stored() {
        // the parser skips the strings it is not asked for unchecked, and one such entry would
        // empty the conversation's whole `history` window
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let mut conv = msg("user", "before").into_bytes();
        conv.extend_from_slice(b"\n{\"role\":\"user\",\"content\":\"\xff\"}\n");
        conv.extend_from_slice(msg("user", "after").as_bytes());
        seed(root, "agent/conversations/c-1.jsonl", &conv);
        let mut p = proposal("p-1");
        p.truncate(p.len() - 1);
        p.extend_from_slice(b",\"extra\":\"\xff\"}");
        seed(root, "agent/proposals/p-1.json", &p);
        let st = store(root);
        let r = import(root, &st);
        assert_eq!((r.appended, r.passed_over), (2, 1), "{r:?}");
        for e in entries(&svc(&st), "c-1") {
            assert!(std::str::from_utf8(&e).is_ok());
        }
        assert!(matches!(
            kept(&r, "agent/proposals/p-1.json"),
            Some(Why::Unparsable(_))
        ));
    }

    #[test]
    fn a_crash_between_the_two_decision_transactions_is_completed_at_the_repeat() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let st = store(root);
        let s = svc(&st);
        let applied = json!({"group_id": "g-1", "items": 2});
        seed(
            root,
            "agent/decisions/p-1.json",
            &decision("accepted", Some(applied.clone())),
        );
        // the import's first transaction committed, then the process died
        let fields = json!({"schema": 1, "decision": "accepted", "at": "2026-01-02T00:00:00Z"});
        s.decision_begin("p-1", &fields).unwrap();
        let r = import(root, &st);
        assert_eq!(r.of(Kind::Decision).imported, 1, "{r:?}");
        let d = s.get(DECISIONS_NS, "p-1").unwrap().unwrap();
        assert_eq!(d.state, DECIDED);
        assert_eq!(body(&d)["applied"], applied);

        // a pending record of the id written another way (another decision) stays as it is
        let other = json!({"schema": 1, "decision": "accepted", "at": "2026-02-02T00:00:00Z"});
        s.decision_begin("p-2", &other).unwrap();
        seed(
            root,
            "agent/decisions/p-2.json",
            &decision("dismissed", None),
        );
        let r = import(root, &st);
        assert_eq!(r.of(Kind::Decision).repeated, 1);
        let d = s.get(DECISIONS_NS, "p-2").unwrap().unwrap();
        assert_eq!(d.state, PENDING);
        assert_eq!(body(&d)["at"], "2026-02-02T00:00:00Z");
    }

    #[test]
    fn a_pending_decision_stays_pending_and_guards_a_retry() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        seed(root, "agent/proposals/p-1.json", &proposal("p-1"));
        let pending = json!({"pending": true, "actions": ["identify"]});
        seed(
            root,
            "agent/decisions/p-1.json",
            &decision("accepted", Some(pending)),
        );
        let st = store(root);
        let s = svc(&st);
        let r = import(root, &st);
        assert_eq!(r.of(Kind::Decision).imported, 1, "{r:?}");
        let d = s.get(DECISIONS_NS, "p-1").unwrap().unwrap();
        assert_eq!(d.state, PENDING);
        assert_eq!(body(&d)["applied"], json!({"pending": true}));
        // the record is the guard: a retried accept is refused, the proposal is not decided
        let retry = json!({"schema": 1, "decision": "accepted", "at": "later"});
        assert!(matches!(
            s.decision_begin("p-1", &retry),
            Err(ServiceError::AlreadyDecided)
        ));
        assert_eq!(
            s.get(PROPOSALS_NS, "p-1").unwrap().unwrap().state,
            UNDECIDED
        );
        // its repeat leaves it pending
        revert(root);
        let snap = snapshot(&st);
        import(root, &st);
        assert_eq!(snapshot(&st), snap);
    }

    #[test]
    fn a_decision_an_older_release_made_after_a_revert_decides_its_proposal() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        seed(root, "agent/proposals/p-1.json", &proposal("p-1"));
        let st = store(root);
        let s = svc(&st);
        import(root, &st);
        assert_eq!(
            s.get(PROPOSALS_NS, "p-1").unwrap().unwrap().state,
            UNDECIDED
        );
        revert(root);
        // release N-1 decides it
        seed(
            root,
            "agent/decisions/p-1.json",
            &decision("dismissed", None),
        );
        let r = import(root, &st);
        assert_eq!(r.of(Kind::Decision).imported, 1);
        assert_eq!(
            r.of(Kind::Proposal).repeated,
            1,
            "its decision set its state"
        );
        assert_eq!(s.get(DECISIONS_NS, "p-1").unwrap().unwrap().state, DECIDED);
        let p = s.get(PROPOSALS_NS, "p-1").unwrap().unwrap();
        assert_eq!((p.state.as_str(), p.body), (DECIDED, proposal("p-1")));
    }

    #[test]
    fn a_proposal_or_task_the_store_holds_is_not_written_again() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let st = store(root);
        let s = svc(&st);
        let first = s
            .ingest(PROPOSALS_NS, "p-1", UNDECIDED, b"{\"held\":1}")
            .unwrap();
        let task_seq = s.ingest(TASKS_NS, "t-1", "done", b"{\"held\":2}").unwrap();
        seed(root, "agent/proposals/p-1.json", &proposal("p-1"));
        seed(root, "agent/tasks/t-1.json", &task("t-1", "done"));
        let r = import(root, &st);
        assert_eq!(r.of(Kind::Proposal).repeated, 1, "{r:?}");
        assert_eq!(r.of(Kind::Task).repeated, 1);
        let p = s.get(PROPOSALS_NS, "p-1").unwrap().unwrap();
        assert_eq!((Some(p.seq), p.body), (first, b"{\"held\":1}".to_vec()));
        assert_eq!(Some(s.get(TASKS_NS, "t-1").unwrap().unwrap().seq), task_seq);
        assert!(root.join(LEGACY_DIR).join("proposals/p-1.json").exists());
        assert!(root.join(LEGACY_DIR).join("tasks/t-1.json").exists());
    }

    #[test]
    fn the_store_unavailable_keeps_every_file() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        append_lines(root, "agent/conversations/c-1.jsonl", &[msg("user", "one")]);
        seed(root, "agent/proposals/p-1.json", &proposal("p-1"));
        seed(
            root,
            "agent/decisions/p-1.json",
            &decision("accepted", None),
        );
        append_lines(
            root,
            RING,
            &[json!({"ns": "heal/x", "id": "a", "state": "s", "body": 1}).to_string()],
        );
        let before = files(root);
        let st = Arc::new(NodeState::without_key(root, "no identity is loaded"));
        let r = import(root, &st);
        assert!(r.stopped.is_some(), "{r:?}");
        // the first file met ends the import: nothing after it is asked of the store
        let refused: Vec<&str> = r
            .kept
            .iter()
            .filter(|k| matches!(k.why, Why::Store(_)))
            .map(|k| k.path.as_str())
            .collect();
        assert_eq!(refused, ["agent/decisions/p-1.json"], "{r:?}");
        assert_eq!(files(root), before, "every file stays where it was");
        assert!(!root.join("node").exists());
        assert_eq!(r.kinds, [Tally::default(); 4]);
    }

    #[test]
    fn files_that_do_not_read_or_parse_stay() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let outside = t.path().join("outside.json");
        fs::write(&outside, proposal("p-link")).unwrap();
        fs::create_dir_all(Kind::Proposal.dir(root)).unwrap();
        symlink(&outside, Kind::Proposal.dir(root).join("p-link.json")).unwrap();
        seed(root, "agent/proposals/p-bad.json", b"{ not json");
        seed(
            root,
            "agent/proposals/p-array.json",
            br#"[1, "p-array", null, null, "chat", "title of it", "b", "2026-01-01T00:00:00Z"]"#,
        );
        seed(root, "agent/proposals/p-other.json", &proposal("p-else"));
        seed(
            root,
            "agent/proposals/p-short.json",
            br#"{"id":"p-short","kind":"chat"}"#,
        );
        let mut big = proposal("p-big");
        big.resize(FILE_MAX as usize + 1, b' ');
        seed(root, "agent/proposals/p-big.json", &big);
        seed(root, "agent/decisions/p-q.json", &decision("maybe", None));
        seed(root, "agent/decisions/p-r.json", b"[1, 2]");
        // decided, by a file that says no more what: its proposal never reads open
        seed(root, "agent/proposals/p-r.json", &proposal("p-r"));
        seed(root, "agent/tasks/t-new.json", &task("t-new", "paused"));
        seed(root, "agent/tasks/t-other.json", &task("t-else", "done"));
        seed(root, "agent/proposals/p-ok.json", &proposal("p-ok"));
        let st = store(root);
        let s = svc(&st);
        let r = import(root, &st);
        for (path, unreadable) in [
            ("agent/proposals/p-link.json", true),
            ("agent/proposals/p-bad.json", false),
            ("agent/proposals/p-array.json", false),
            ("agent/proposals/p-other.json", false),
            ("agent/proposals/p-short.json", false),
            ("agent/proposals/p-big.json", true),
            ("agent/decisions/p-q.json", false),
            ("agent/decisions/p-r.json", false),
            ("agent/tasks/t-new.json", false),
            ("agent/tasks/t-other.json", false),
        ] {
            let why = kept(&r, path).unwrap_or_else(|| panic!("{path} kept: {r:?}"));
            assert_eq!(
                matches!(why, Why::Unreadable(_)),
                unreadable,
                "{path}: {why}"
            );
            assert!(
                fs::symlink_metadata(root.join(path)).is_ok(),
                "{path} stays"
            );
            // never the content in the reason
            assert!(!why.to_string().contains("title of"), "{why}");
        }
        assert_eq!(r.of(Kind::Proposal).imported, 1, "p-ok only");
        assert_eq!(kept(&r, "agent/proposals/p-r.json"), Some(&Why::Decision));
        assert!(root.join("agent/proposals/p-r.json").exists());
        assert!(s.get(PROPOSALS_NS, "p-ok").unwrap().is_some());
        for id in [
            "p-link", "p-bad", "p-array", "p-other", "p-else", "p-short", "p-big", "p-r",
        ] {
            assert!(s.get(PROPOSALS_NS, id).unwrap().is_none(), "{id}");
        }
        assert!(s.get(DECISIONS_NS, "p-q").unwrap().is_none());
        assert_eq!(
            fs::read(&outside).unwrap(),
            proposal("p-link"),
            "the link's target untouched"
        );
        assert!(
            fs::symlink_metadata(Kind::Proposal.dir(root).join("p-link.json"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    /// `serde_json` reads no more than 128 levels: what it reads, a thread's stack holds.
    #[test]
    fn a_line_nested_as_deep_as_it_parses_is_cut() {
        let cut = |n: usize| {
            let (open, close) = ("[".repeat(n), "]".repeat(n));
            let long = "x".repeat(STORED_MESSAGE_MAX);
            let line = format!(r#"{{"role":"user","content":{open}"{long}"{close}}}"#);
            let thread = std::thread::Builder::new().stack_size(2 << 20);
            let read = thread.spawn(move || message_body(line.as_bytes())).unwrap();
            read.join().unwrap()
        };
        let body = cut(126).unwrap();
        assert!(body.len() <= STORED_MESSAGE_MAX && body.starts_with(b"{\"content\":[["));
        assert_eq!(cut(127), None);
    }

    #[test]
    fn a_long_line_is_cut_with_the_marker_and_a_huge_one_passed_over() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let long = "x".repeat(600 * 1024);
        let tool = json!({"role": "tool", "tool_call_id": "call-9", "content": long}).to_string();
        let huge = msg("tool", &"y".repeat(LINE_MAX + 1));
        let lines = [
            msg("user", "short"),
            tool,
            huge,
            json!({"not": "a message"}).to_string(),
            String::new(),
            json!({"role": "robot", "content": "no"}).to_string(),
            "[1,2,3]".to_string(),
            msg("assistant", "after"),
        ];
        append_lines(root, "agent/conversations/c-1.jsonl", &lines);
        let st = store(root);
        let s = svc(&st);
        let r = import(root, &st);
        assert_eq!(r.appended, 3, "{r:?}");
        assert_eq!(r.passed_over, 5);
        assert_eq!(
            legacy_lines(&s, "c-1"),
            8,
            "every line counts, stored or not"
        );
        let e = entries(&s, "c-1");
        assert_eq!(e[0], lines[0].as_bytes());
        assert_eq!(e[2], lines[7].as_bytes());
        assert!(e[1].len() <= STORED_MESSAGE_MAX, "{}", e[1].len());
        let cut: Value = serde_json::from_slice(&e[1]).unwrap();
        assert_eq!(cut["role"], "tool");
        assert_eq!(cut["tool_call_id"], "call-9", "the pairing id is never cut");
        let content = cut["content"].as_str().unwrap();
        assert!(content.ends_with(CUT_MARKER));
        assert!(content.starts_with("xxxx"), "the head is kept");
        // a message that fits is stored as written
        assert!(
            STORED_MESSAGE_MAX - e[1].len() < 64,
            "cut no further than it needs"
        );
    }

    /// Every write of the record (`ns`, `id`) fails in SQLite until [`mend`].
    fn fail_at(store: &Arc<NodeState>, ns: &str, id: &str) {
        batch(
            store,
            &format!(
                "CREATE TRIGGER fail_at BEFORE INSERT ON records WHEN NEW.ns = '{ns}' AND \
                 NEW.id = '{id}' BEGIN SELECT RAISE(ABORT, 'disk full'); END"
            ),
        );
    }

    fn mend(store: &Arc<NodeState>) {
        batch(store, "DROP TRIGGER fail_at");
    }

    fn batch(store: &Arc<NodeState>, sql: &str) {
        store
            .write(Durability::Full, |w| -> Result<(), StateError> {
                Ok(w.tx().execute_batch(sql)?)
            })
            .unwrap();
    }

    /// Three proposals, the first two decided, a task and a conversation, as release N-1 left them.
    fn seed_decided(root: &Path) {
        for id in ["p-1", "p-2", "p-3"] {
            seed(root, &format!("agent/proposals/{id}.json"), &proposal(id));
        }
        for id in ["p-1", "p-2"] {
            let sent = json!({"message_id": format!("msg-{id}")});
            seed(
                root,
                &format!("agent/decisions/{id}.json"),
                &decision("accepted", Some(sent)),
            );
        }
        seed(root, "agent/tasks/t-1.json", &task("t-1", "done"));
        append_lines(root, "agent/conversations/c-1.jsonl", &[msg("user", "one")]);
    }

    fn state_of(s: &StateService, ns: &str, id: &str) -> Option<String> {
        s.get(ns, id).unwrap().map(|r| r.state)
    }

    /// The proposals release N-1's route lists open: a file under `agent/proposals/` with no decision
    /// that reads beside it (that route's `read_decision`).
    fn older_open(root: &Path) -> Vec<String> {
        let read = |kind: Kind, id: &str| fs::read(root.join(kind.places(id).0)).ok();
        files(&Kind::Proposal.dir(root))
            .iter()
            .filter_map(|name| Kind::Proposal.id_of(OsStr::new(name)))
            .filter(|id| read(Kind::Decision, id).is_none_or(|b| DecisionFile::parse(&b).is_err()))
            .collect()
    }

    #[test]
    fn a_store_error_anywhere_leaves_no_decided_proposal_open() {
        for (ns, id) in [
            (DECISIONS_NS, "p-1"),
            (DECISIONS_NS, "p-2"),
            (PROPOSALS_NS, "p-1"),
            (PROPOSALS_NS, "p-2"),
            (PROPOSALS_NS, "p-3"),
            (TASKS_NS, "t-1"),
            (CONVERSATIONS_NS, "c-1"),
        ] {
            let at = format!("{ns}/{id}");
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            seed_decided(root);
            let st = store(root);
            let s = svc(&st);
            fail_at(&st, ns, id);
            let r = import(root, &st);
            assert!(r.stopped.is_some(), "{at}: {r:?}");
            // the older release's route, which knows a decision only by its file
            let open = older_open(root);
            assert!(open.iter().all(|id| id == "p-3"), "{at}: {open:?}");
            // the store, which knows one only by its record
            for p in ["p-1", "p-2"] {
                if state_of(&s, PROPOSALS_NS, p).is_some() {
                    assert_eq!(
                        state_of(&s, DECISIONS_NS, p).as_deref(),
                        Some(DECIDED),
                        "{at}"
                    );
                }
            }
            if ns == CONVERSATIONS_NS {
                // a conversation the store fails on holds back nothing before it
                assert_eq!(files(&root.join("agent/conversations")), ["c-1.jsonl"]);
                assert_eq!(r.kinds.iter().map(|k| k.moved).sum::<u64>(), 6, "{r:?}");
            }

            mend(&st);
            let r = import(root, &st);
            assert_eq!((r.stopped, r.kept), (None, vec![]), "{at}");
            for (p, state) in [("p-1", DECIDED), ("p-2", DECIDED), ("p-3", UNDECIDED)] {
                assert_eq!(
                    state_of(&s, PROPOSALS_NS, p).as_deref(),
                    Some(state),
                    "{at}"
                );
            }
            assert_eq!(files(&root.join(LEGACY_DIR)).len(), 7, "{at}");
        }
    }

    #[test]
    fn a_decision_decides_the_proposal_a_sweep_took_before_it() {
        // the import stopped at the decisions, and the store holds every proposal undecided from an
        // earlier run (reverted since; the spool leaves such a file: `state/spool.rs`)
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        seed_decided(root);
        let st = store(root);
        let s = svc(&st);
        fail_at(&st, DECISIONS_NS, "p-1");
        assert!(import(root, &st).stopped.is_some());
        mend(&st);
        for id in ["p-1", "p-2", "p-3"] {
            s.ingest(PROPOSALS_NS, id, UNDECIDED, &proposal(id))
                .unwrap();
            fs::remove_file(Kind::Proposal.dir(root).join(format!("{id}.json"))).unwrap();
        }
        let r = import(root, &st);
        assert_eq!(
            (r.of(Kind::Decision).imported, r.kept.len()),
            (2, 0),
            "{r:?}"
        );
        for (id, state) in [("p-1", DECIDED), ("p-2", DECIDED), ("p-3", UNDECIDED)] {
            assert_eq!(
                state_of(&s, PROPOSALS_NS, id).as_deref(),
                Some(state),
                "{id}"
            );
        }
        // one whose decision the store held already, its file still there (a crash between them)
        revert(root);
        s.set_state(PROPOSALS_NS, "p-1", UNDECIDED).unwrap();
        assert_eq!(import(root, &st).of(Kind::Decision).imported, 1);
        assert_eq!(state_of(&s, PROPOSALS_NS, "p-1").as_deref(), Some(DECIDED));
    }

    #[test]
    fn a_decision_s_file_stays_while_its_proposal_s_does() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        seed_decided(root);
        // p-1's legacy place is taken, so its file stays
        seed(root, "agent/legacy-v0/proposals/p-1.json", b"kept before");
        let st = store(root);
        let s = svc(&st);
        let r = import(root, &st);
        assert_eq!(kept(&r, "agent/proposals/p-1.json"), Some(&Why::Held));
        let why = kept(&r, "agent/decisions/p-1.json");
        assert!(matches!(why, Some(Why::Move(_))), "{r:?}");
        assert!(root.join("agent/decisions/p-1.json").exists());
        assert!(!root.join("agent/decisions/p-2.json").exists());
        // recorded all the same: the store's own guard
        assert_eq!(state_of(&s, DECISIONS_NS, "p-1").as_deref(), Some(DECIDED));
        // the two go together once the place is free
        fs::remove_file(root.join("agent/legacy-v0/proposals/p-1.json")).unwrap();
        let r = import(root, &st);
        assert_eq!(
            (r.of(Kind::Proposal).moved, r.of(Kind::Decision).moved),
            (1, 1)
        );
        assert!(r.kept.is_empty(), "{r:?}");
    }

    #[test]
    fn a_file_the_disk_has_no_room_for_is_not_begun() {
        assert!(room_for(0, WAL_ROOM) && !room_for(1, WAL_ROOM));
        assert!(room_for(10, WAL_ROOM + 10 * ROOM));
        assert!(!room_for(u64::MAX, u64::MAX - 1));
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let big: Vec<String> = (0..64).map(|_| msg("user", &"b".repeat(1024))).collect();
        append_lines(root, "agent/conversations/c-big.jsonl", &big);
        append_lines(
            root,
            "agent/conversations/c-small.jsonl",
            &[msg("user", "s")],
        );
        let rec = |id: &str| json!({"ns": "heal/x", "id": id, "state": "s", "body": 1}).to_string();
        append_lines(
            root,
            RING,
            &(0..2048).map(|i| rec(&i.to_string())).collect::<Vec<_>>(),
        );
        let before = files(root);
        let st = store(root);
        let mut run = Run::new(root, &st);
        run.free = |_| Some(WAL_ROOM + 64 * 1024);
        let r = run.all();
        assert_eq!(
            kept(&r, "agent/conversations/c-big.jsonl"),
            Some(&Why::NoRoom),
            "{r:?}"
        );
        assert_eq!(kept(&r, RING), Some(&Why::NoRoom));
        assert_eq!((r.appended, r.records, r.stopped), (1, 0, None));
        assert_eq!(files(root).iter().filter(|f| before.contains(f)).count(), 2);
        // with the disk's real figure they go
        let r = import(root, &st);
        assert_eq!(
            (r.appended, r.records, r.kept.len()),
            (64, 2048, 0),
            "{r:?}"
        );
    }

    #[test]
    fn a_link_in_place_of_legacy_v0_is_never_followed() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let elsewhere = tempfile::tempdir().unwrap();
        seed(root, "agent/proposals/p-1.json", &proposal("p-1"));
        symlink(elsewhere.path(), root.join(LEGACY_DIR)).unwrap();
        let st = store(root);
        let r = import(root, &st);
        assert!(
            matches!(kept(&r, "agent/proposals/p-1.json"), Some(Why::Move(_))),
            "{r:?}"
        );
        assert!(root.join("agent/proposals/p-1.json").exists());
        assert!(
            files(elsewhere.path()).is_empty(),
            "nothing written through the link"
        );
        // once a directory stands there the next start's repeat moves it
        fs::remove_file(root.join(LEGACY_DIR)).unwrap();
        let r = import(root, &st);
        assert_eq!(
            (r.of(Kind::Proposal).repeated, r.of(Kind::Proposal).moved),
            (1, 1)
        );
    }

    #[test]
    fn the_line_reader_gives_the_lines_str_lines_gives_and_reads_past_a_long_one() {
        fn read(bytes: &[u8], cap: usize) -> Vec<Option<Vec<u8>>> {
            let mut r = LineReader::new(bytes, cap);
            let mut out = Vec::new();
            while let Some(l) = r.next_line().unwrap() {
                out.push(l);
            }
            out
        }
        let t = |s: &str| Some(s.as_bytes().to_vec());
        assert_eq!(read(b"", 8), vec![]);
        assert_eq!(read(b"a\nb", 8), vec![t("a"), t("b")]);
        assert_eq!(read(b"a\nb\n", 8), vec![t("a"), t("b")]);
        assert_eq!(read(b"\n\n", 8), vec![t(""), t("")]);
        assert_eq!(
            read(b"12345678\n123456789\nz", 8),
            vec![t("12345678"), None, t("z")]
        );
        // across the reader's buffer
        let mut big = vec![b'q'; 200_000];
        big.push(b'\n');
        big.extend_from_slice(b"next");
        assert_eq!(read(&big, 100_000), vec![None, t("next")]);
        assert_eq!(read(&big, 200_000).len(), 2);
    }

    /// Measured at build (debug): the import's time and the WAL it leaves for a node with 200
    /// conversations of 50 lines (about 300 B each) and one of 16 MiB. Run with `--ignored`.
    #[test]
    #[ignore]
    fn measure_the_import() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let line = msg("assistant", &"z".repeat(280));
        let fifty: Vec<String> = (0..50).map(|_| line.clone()).collect();
        for i in 0..200 {
            append_lines(root, &format!("agent/conversations/c-{i:03}.jsonl"), &fifty);
        }
        let st = store(root);
        let at = std::time::Instant::now();
        let r = import(root, &st);
        let small = at.elapsed();
        let wal = fs::metadata(root.join("node/state.db-wal"))
            .map(|m| m.len())
            .unwrap_or(0);
        assert_eq!(r.appended, 10_000);
        let big_line = msg("assistant", &"w".repeat(16 * 1024));
        let many: Vec<String> = (0..1024).map(|_| big_line.clone()).collect();
        append_lines(root, "agent/conversations/c-big.jsonl", &many);
        let at = std::time::Instant::now();
        let r = import(root, &st);
        let big = at.elapsed();
        let wal_big = fs::metadata(root.join("node/state.db-wal"))
            .map(|m| m.len())
            .unwrap_or(0);
        assert_eq!(r.appended, 1024);
        let empty = tempfile::tempdir().unwrap();
        for kind in Kind::ALL {
            fs::create_dir_all(kind.dir(empty.path())).unwrap();
        }
        let at = std::time::Instant::now();
        assert!(import(empty.path(), &st).is_empty());
        let none = at.elapsed();
        eprintln!(
            "measure: 200 x 50 lines {small:?} (WAL {wal} B); one 16 MiB file {big:?} (WAL \
             {wal_big} B); a start with no legacy file {none:?}"
        );
    }
}
