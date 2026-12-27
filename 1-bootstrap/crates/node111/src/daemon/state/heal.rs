//! Layer 8 (`os/8-storage/README.md` §3 J2, J8 row `state/heal/{run,inbox,undo}`; §5.1's path
//! table row `state/heal/` (0700); §21 "Hand-off to Layer 9"; §18 G13 (7); row D4): the J2 fold at
//! start.
//!
//! **The three files** (J2). Three small files stay plaintext (0600, atomic writes) because a shell
//! hook writes them or they must be read before the store opens: the run marker `state/heal/run`
//! and the armed undo record `state/heal/undo` (`111d`'s), and the witness inbox
//! `state/heal/inbox`, one line per daemon exit (code, signal, boot id; no free text), the newest
//! 256 kept by the hook through a temp file and a rename, so a crash loop with the store unopenable
//! cannot grow it; an exit with status 75, the daemon's answer to a store verb holding `node/lock`
//! (§13.2), is recorded with its code and never counted as a crash. Their formats are Layer 9's
//! (its §3.3, §7.4): this module reads bytes and parses none of them.
//!
//! **The fold** ([`fold_at_start`], from `state::start`, before the legacy import and the spool
//! sweep, before the daemon serves): `state/heal/` made 0700 ([`DIR_MODE`]; created at the first
//! start, so the hook, which never creates it, has somewhere to write); one `lstat` per file (the
//! three, and a [`BATCH`] a fold set aside and did not clear); the [`Folder`] Layer 9 registers
//! ([`register`]; Layer 9's row D16, a fake in these tests) asked whether it takes what stands
//! ([`Folder::wants`]), before anything is read or the store opens; then, inside one transaction
//! this module opens and commits `synchronous = FULL` ([`Durability::Full`]: the write precedes
//! an unlink, §2.2 rule 3), the inbox set aside as a batch, the files that stand read once (a
//! regular file of at most [`FILE_MAX`], a link never followed, a FIFO never waited on) and handed
//! to the folder, which writes them into `heal/` through J9's writes ([`Ops`]); and only after that
//! commit are the files the folder says its write settled ([`Settled`]) removed, and the directory
//! synced. A file the folder does not settle stays (Layer 9's run marker, rewritten before this
//! fold, outlives the run; an undo record the human must resolve stays for them).
//!
//! **Replays** (row D4's review). A crash or a failed removal between the commit and the clear
//! hands the same files again at the next start, and the hook, which runs at every exit, may have
//! rewritten the inbox by then (a line appended, the oldest dropped at 256). So the inbox is never
//! handed where the hook writes: inside the fold's transaction, before any of it is read, it is
//! renamed to [`BATCH`] beside a fresh [`BatchId`] ([`BATCH_ID`], written first), and both renames
//! are synced before the write commits. A batch comes back byte-for-byte under its id until it is
//! cleared, and the hook writes the next exits to a new `inbox`. The folder keys each line by the
//! batch's id and the line's index (`INSERT OR IGNORE`, [`Ops::ingest`]), never by the line's
//! bytes: two exits of one kind in one boot write the same line, so two batches with the same bytes
//! are two batches. A start that finds a batch and a newer inbox folds the batch first, then, once
//! it is cleared, the inbox alone, in a second transaction (two rounds; the oldest lines first, as
//! Layer 9 §3.3 rule 5 classifies them).
//!
//! **When nothing is written** ([`Outcome::Kept`]): the store does not open (§2.2 rule 8: no key,
//! a newer schema, a damaged file): the files stay as they stood (nothing set aside), the start
//! goes on, and `node_state.reason` ([`NodeState::status`]) names the reason, which the Repairs
//! page shows (J2); the disk has no room for a round's files ([`Why::NoRoom`]: three times their
//! sizes and 4 MiB, the legacy import's rule, `state/legacy.rs`: a full disk keeps a WAL no
//! checkpoint can empty), and they wait as they stood; the folder refused, or SQLite did (the
//! transaction rolled back; an inbox already set aside stays a batch, under its id, for the next
//! start). The `heal` class's `full` (§4.5) is not read: the budget's pass sets it, in memory, and
//! none has run at a start. With no folder registered (Layer 9 not built), or one that declines
//! what stands, nothing is read and the files stay.
//!
//! **Never adds** (§1 rule 2): a read of `state/heal/` beyond one `lstat` per file at start (four:
//! the three and a batch; a file that stands there is read once, after one `statvfs` for the round
//! that folds it; nothing is read at any other time), a timer, a write while the files are absent
//! (no store open, no transaction, no rename, no unlink, no sync: the only writes with no file
//! present are the directory's creation at the first start and its mode's reset when it differs).
use super::legacy::room_for;
use super::service::{Ops, ServiceError, MAX_BODY};
use super::{Durability, NodeState, Reason, StateError};
use crate::daemon::fabric::disk_space;
use crate::daemon::DaemonLayout;
use crate::util::fs::{atomic_write, fsync_dir};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// The directory under `<root>/state/` (§5.1's path table; J8): `state/heal/`.
pub const DIR: &str = "heal";
/// `state/heal/`'s mode (§5.1's path table, J8): the daemon's user only.
pub const DIR_MODE: u32 = 0o700;
/// The most of one J2 file the fold reads: one record body (J9's [`MAX_BODY`]), so whatever the
/// folder writes of a file fits one record. A larger file is handed as [`Content::TooLarge`],
/// unread (sizes before parse); Layer 9's writers keep them far below it (the marker at most
/// 128 B, the inbox 256 lines of at most 96 B).
pub const FILE_MAX: u64 = MAX_BODY as u64;
/// The name an inbox is set aside under for its fold (§3 J2; the replay rule above): Layer 8's, in
/// `state/heal/` only between the fold that renamed the inbox to it and the clear after that
/// fold's commit; the hook never writes it.
pub const BATCH: &str = "inbox.fold";
/// The id of the [`BATCH`] that stands, beside it: 32 lowercase hex digits and a newline, 0600,
/// written (atomically, synced) before the inbox is renamed and removed after the batch.
pub const BATCH_ID: &str = "inbox.fold.id";
/// The most of [`BATCH_ID`] the fold reads (33 B written).
const BATCH_ID_MAX: u64 = 64;

/// `<root>/state/heal/` (§5.1's path table; J2).
pub fn dir(root: &Path) -> PathBuf {
    root.join("state").join(DIR)
}

/// One of J2's three files (§3 J2; J8 row `state/heal/{run,inbox,undo}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum J2File {
    /// `state/heal/run`, the run marker (Layer 9 §3.3 rule 1): `111d` writes it.
    Run,
    /// `state/heal/inbox`, the witness inbox (Layer 9 §3.3 rule 4): one line per daemon exit, the
    /// newest 256, written by Layer 9's hook; folded as a [`BATCH`].
    Inbox,
    /// `state/heal/undo`, the armed undo record of an apply in progress (Layer 9 §7.4 step 2):
    /// `111d` writes it.
    Undo,
}

impl J2File {
    /// The three, in the order the fold reads them.
    pub const ALL: [J2File; 3] = [J2File::Run, J2File::Inbox, J2File::Undo];

    /// The file's name under `state/heal/`.
    pub fn name(self) -> &'static str {
        match self {
            J2File::Run => "run",
            J2File::Inbox => "inbox",
            J2File::Undo => "undo",
        }
    }

    fn index(self) -> usize {
        match self {
            J2File::Run => 0,
            J2File::Inbox => 1,
            J2File::Undo => 2,
        }
    }

    fn bit(self) -> u8 {
        1 << self.index()
    }
}

impl fmt::Display for J2File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "state/heal/{}", self.name())
    }
}

/// What the fold found at one J2 path. The bytes are untrusted (a shell hook writes the inbox):
/// the folder parses them, bounded. `Debug` shows a length, never the bytes (an undo record holds
/// a snapshot of the node's settings).
#[derive(Clone, PartialEq, Eq)]
pub enum Content {
    /// The file's bytes as read, at most [`FILE_MAX`].
    Bytes(Vec<u8>),
    /// A regular file larger than [`FILE_MAX`]: not read; its size.
    TooLarge(u64),
    /// Something stands at the path that the fold does not read (not a regular file: a link is
    /// never followed, a FIFO never waited on), or its read failed: why, display text only.
    Unreadable(String),
}

impl fmt::Debug for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Content::Bytes(b) => write!(f, "Bytes({} B)", b.len()),
            Content::TooLarge(n) => write!(f, "TooLarge({n} B)"),
            Content::Unreadable(why) => write!(f, "Unreadable({why})"),
        }
    }
}

/// A set-aside inbox's id (§3 J2; the replay rule in this module's doc): 16 bytes from the OS's
/// random source (no clock), minted when the inbox is set aside as a [`BATCH`] and kept beside it
/// ([`BATCH_ID`]) until it is cleared: the same at every replay of that batch, never the same for
/// two batches. Shown as 32 lowercase hex digits, a J9 id's characters.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BatchId([u8; 16]);

impl BatchId {
    /// The id of these bytes (the folder's tests build their own).
    pub const fn from_bytes(bytes: [u8; 16]) -> BatchId {
        BatchId(bytes)
    }

    /// A fresh id from the OS's random source.
    pub fn mint() -> io::Result<BatchId> {
        let mut b = [0u8; 16];
        getrandom::getrandom(&mut b)
            .map_err(|e| io::Error::other(format!("the OS random source: {e}")))?;
        Ok(BatchId(b))
    }

    /// The id [`BATCH_ID`] holds: 32 lowercase hex digits, a newline after them or not.
    fn parse(bytes: &[u8]) -> Option<BatchId> {
        let hex = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        if hex.len() != 32 {
            return None;
        }
        let mut out = [0u8; 16];
        for (byte, pair) in out.iter_mut().zip(hex.as_chunks::<2>().0) {
            *byte = (nibble(pair[0])? << 4) | nibble(pair[1])?;
        }
        Some(BatchId(out))
    }
}

fn nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

impl fmt::Display for BatchId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for BatchId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BatchId({self})")
    }
}

/// The J2 files one round of the fold hands the folder: what stood, as read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    files: [Option<Content>; 3],
    batch: Option<BatchId>,
}

impl Found {
    /// What stands at `file`'s path, `None` when nothing does (for [`J2File::Inbox`], the
    /// [`BATCH`] it was set aside as).
    pub fn get(&self, file: J2File) -> Option<&Content> {
        self.files[file.index()].as_ref()
    }

    /// The id of the batch the inbox's lines were read from (the replay rule): `Some` whenever
    /// [`J2File::Inbox`] is handed from a [`BATCH`]; `None` with no inbox, and for an inbox that
    /// is not a regular file, which is handed in place ([`Content::Unreadable`]), never set
    /// aside.
    pub fn batch(&self) -> Option<BatchId> {
        self.batch
    }

    /// Whether none of the three stands there.
    pub fn is_empty(&self) -> bool {
        self.files.iter().all(Option::is_none)
    }

    /// The files that stand there, in [`J2File::ALL`]'s order.
    pub fn present(&self) -> impl Iterator<Item = (J2File, &Content)> + '_ {
        J2File::ALL
            .into_iter()
            .filter_map(|f| self.get(f).map(|c| (f, c)))
    }

    /// `found` with `content` at `file` (the folder's tests build their own).
    pub fn with(mut self, file: J2File, content: Content) -> Found {
        self.files[file.index()] = Some(content);
        self
    }

    /// `found` with the inbox's lines from the batch `id` (the folder's tests build their own).
    pub fn with_batch(mut self, id: BatchId) -> Found {
        self.batch = Some(id);
        self
    }
}

/// Which of the files the folder's write settles (J2 "clears them only after that write
/// committed"): Layer 8 removes exactly those, after the commit, and keeps every other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Settled(u8);

impl Settled {
    /// None: every file stays.
    pub const NONE: Settled = Settled(0);
    /// All three.
    pub const ALL: Settled = Settled(0b111);

    /// `self` and `file`.
    pub fn with(self, file: J2File) -> Settled {
        Settled(self.0 | file.bit())
    }

    /// Whether `file` is settled.
    pub fn contains(self, file: J2File) -> bool {
        self.0 & file.bit() != 0
    }
}

/// Layer 9's folder (§3 J2; §21 "Hand-off to Layer 9"; Layer 9's row D16), [`register`]ed once
/// before `state::start`: it writes the J2 files into `heal/` and says which its write settles.
///
/// **Rounds.** [`fold`](Folder::fold) is called once per start, or twice when a [`BATCH`] a fold
/// set aside and did not clear stands beside a newer inbox: first the marker, the undo record and
/// the batch (the oldest lines), then, once that batch is cleared, the newer inbox alone. Each
/// round is its own transaction and its own clear.
///
/// **Replays.** A crash or a failed removal between a commit and the clear hands the same files
/// again at the next start. The inbox's lines come back byte-for-byte under the same
/// [`Found::batch`] id; key each line by that id and its index, through [`Ops::ingest`], never by
/// its bytes (two exits of one kind in one boot write the same line; two batches with the same
/// bytes are two batches). A batch the folder does not settle stays and comes back at each start,
/// and the inbox written after it waits behind it. The marker and the undo record come back as
/// they stand (`111d` rewrites them; J8 keeps one record each).
pub trait Folder: Send + Sync {
    /// Whether the folder has anything to write for the files that stand (`standing`, in
    /// [`J2File::ALL`]'s order; [`J2File::Inbox`] for a [`BATCH`] as for the inbox), asked once per
    /// start after the `lstat`s and before anything is read or the store opens: `false`, and
    /// nothing is read, nothing written, the store not opened, every file stays (row D4's review:
    /// Layer 9's marker outlives the run, so a start with nothing new need not open the store).
    /// The default takes whatever stands.
    fn wants(&self, _standing: &[J2File]) -> bool {
        true
    }

    /// Writes what it takes of `found` into `heal/` through `ops`, J9's writes inside the round's
    /// transaction (`synchronous = FULL`), which Layer 8 commits once this returns `Ok`, and
    /// answers which of the files that write settles: Layer 8 removes exactly those, after the
    /// commit. An error rolls the transaction back: nothing is written and every file stays (an
    /// inbox already set aside stays a batch, under its id). Called only with a file present. The
    /// store's I/O lock is held across the call: the folder reaches the store through `ops` only
    /// (a [`super::service::StateService`] call from inside it would wait on that lock).
    fn fold(&self, found: &Found, ops: &Ops<'_>) -> Result<Settled, ServiceError>;
}

/// The folder Layer 9 registered, one per process (one daemon).
static FOLDER: Mutex<Option<Arc<dyn Folder>>> = Mutex::new(None);

/// Registers Layer 9's folder (its row D16, from `daemon/mod.rs`, before `state::start`), replacing
/// an earlier one, which it returns. With none registered the fold reads nothing and the files
/// stay.
pub fn register(folder: Arc<dyn Folder>) -> Option<Arc<dyn Folder>> {
    FOLDER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .replace(folder)
}

/// The folder [`register`] holds, if any.
pub fn registered() -> Option<Arc<dyn Folder>> {
    FOLDER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Why a round wrote nothing: its files stay, for the next start (J2).
#[derive(Debug)]
pub enum Why {
    /// The store does not open (§2.2 rule 8): `node_state.reason` names the same reason
    /// ([`NodeState::status`]).
    Unavailable(Reason),
    /// The free space cannot hold the round's transaction (`legacy::room_for`): nothing set aside,
    /// nothing read.
    NoRoom,
    /// The folder refused, or SQLite did: the transaction rolled back.
    Failed(ServiceError),
    /// The inbox could not be set aside as a batch, or the batch's id not read or written: the
    /// transaction rolled back.
    SetAside(String),
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Why::Unavailable(r) => r.fmt(f),
            Why::NoRoom => f.write_str("the disk has no room to fold them"),
            Why::Failed(e) => write!(f, "the fold was not written: {e}"),
            Why::SetAside(e) => write!(f, "the inbox was not set aside for its fold: {e}"),
        }
    }
}

/// What one fold did.
#[derive(Debug)]
pub enum Outcome {
    /// No folder is registered (Layer 9 not built): nothing read, nothing written; the files stay.
    NoFolder,
    /// None of the files stands there: nothing read beyond the four `lstat`s, nothing written, the
    /// store not opened.
    Nothing,
    /// The folder declined what stands ([`Folder::wants`]): nothing read beyond the `lstat`s,
    /// nothing written, the store not opened; the files stay.
    Declined,
    /// The folder's write committed (`FULL`), once or in two rounds; then the files it settled
    /// were removed.
    Folded {
        /// The rounds whose write committed: 1, or 2 when a batch stood beside a newer inbox.
        rounds: u8,
        /// The settled files, removed (the inbox once per round that cleared one).
        cleared: Vec<J2File>,
        /// The files that stay: not settled, or a newer inbox waiting behind its batch.
        kept: Vec<J2File>,
        /// Settled files whose removal failed, and why: they stay, and the next start hands them
        /// again.
        stuck: Vec<(J2File, String)>,
        /// Why the second round wrote nothing: the newer inbox stays, set aside, for the next
        /// start.
        later: Option<Why>,
    },
    /// Nothing was written: every file stays.
    Kept(Why),
}

/// The J2 fold at start (§3 J2), from `state::start` before the legacy import and the spool sweep,
/// before the daemon serves: `state/heal/` made 0700, then [`fold`] with the folder Layer 9
/// registered into the store `state::start` made current. Whatever happens the start goes on: a
/// failure is one line on stderr (names and reasons, never a file's content), and the files stay.
pub fn fold_at_start(layout: &DaemonLayout) {
    let dir = dir(&layout.root);
    if let Err(e) = prepare_dir(&dir) {
        eprintln!("111 daemon: state/heal/: {e}; the J2 files are not folded");
        return;
    }
    let Some(store) = super::current() else {
        return;
    };
    let folder = registered();
    match fold(&dir, &store, folder.as_deref()) {
        Outcome::NoFolder | Outcome::Nothing | Outcome::Declined => {}
        Outcome::Folded { stuck, later, .. } => {
            for (file, why) in stuck {
                eprintln!(
                    "111 daemon: {file} was folded but stays ({why}): the next start folds it \
                     again"
                );
            }
            if let Some(why) = later {
                eprintln!("111 daemon: state/heal/inbox stays, not folded: {why}");
            }
        }
        Outcome::Kept(why) => {
            eprintln!("111 daemon: the J2 files under state/heal/ stay, not folded: {why}");
        }
    }
}

/// One fold (§3 J2) of the files in `dir` into `store` by `folder`: with no folder, nothing; with
/// no file present, nothing beyond one `lstat` each; with the folder declining what stands,
/// nothing more; else one round (two when a [`BATCH`] stands beside a newer inbox), each one
/// `FULL` transaction that sets the inbox aside, reads the files and hands them to the folder,
/// and, after its commit, removes the settled ones and syncs `dir`. A store that does not open, a
/// disk with no room for the round, a folder or SQLite error: nothing written, every file kept
/// ([`Outcome::Kept`]).
pub fn fold(dir: &Path, store: &Arc<NodeState>, folder: Option<&dyn Folder>) -> Outcome {
    fold_within(dir, store, folder, &|| disk_space(dir).map(|d| d.free))
}

/// [`fold`] with the disk's free bytes from `free`, asked once as each round begins and never
/// before (`None`: `statvfs` did not answer, which holds nothing back).
fn fold_within(
    dir: &Path,
    store: &Arc<NodeState>,
    folder: Option<&dyn Folder>,
    free: &dyn Fn() -> Option<u64>,
) -> Outcome {
    let Some(folder) = folder else {
        return Outcome::NoFolder;
    };
    let standing = Standing::scan(dir);
    let files = standing.files();
    if files.is_empty() {
        return Outcome::Nothing;
    }
    if !folder.wants(&files) {
        return Outcome::Declined;
    }
    let batch = standing.batch != At::Absent;
    let inbox = standing.inbox != At::Absent;
    let first = Hand {
        run: standing.run != At::Absent,
        undo: standing.undo != At::Absent,
        lines: match (batch, inbox) {
            (true, _) => Lines::Batch,
            (false, true) => Lines::Inbox(standing.inbox),
            (false, false) => Lines::None,
        },
    };
    let mut done = Done::default();
    if let Err(why) = round(dir, store, folder, first, free, &mut done) {
        return Outcome::Kept(why);
    }
    let mut later = None;
    if batch && inbox {
        // the batch went first; the inbox the hook wrote since follows, once that batch is gone
        let second = Hand {
            run: false,
            undo: false,
            lines: Lines::Inbox(standing.inbox),
        };
        let waits = if done.batch_cleared {
            match round(dir, store, folder, second, free, &mut done) {
                Ok(()) => false,
                Err(why) => {
                    later = Some(why);
                    true
                }
            }
        } else {
            true
        };
        if waits && !done.kept.contains(&J2File::Inbox) {
            done.kept.push(J2File::Inbox);
        }
    }
    Outcome::Folded {
        rounds: done.rounds,
        cleared: done.cleared,
        kept: done.kept,
        stuck: done.stuck,
        later,
    }
}

/// What one `lstat` found at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Absent,
    /// A regular file.
    File,
    /// Anything else (a link, a FIFO, a directory), or a `stat` that failed.
    Other,
}

fn at(path: &Path) -> At {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() => At::File,
        Ok(_) => At::Other,
        Err(e) if e.kind() == io::ErrorKind::NotFound => At::Absent,
        Err(_) => At::Other,
    }
}

/// The fold's four `lstat`s (§3 J2): the three files and a batch.
#[derive(Debug, Clone, Copy)]
struct Standing {
    run: At,
    inbox: At,
    undo: At,
    batch: At,
}

impl Standing {
    fn scan(dir: &Path) -> Standing {
        Standing {
            run: at(&dir.join(J2File::Run.name())),
            inbox: at(&dir.join(J2File::Inbox.name())),
            undo: at(&dir.join(J2File::Undo.name())),
            batch: at(&dir.join(BATCH)),
        }
    }

    /// The files that stand, in [`J2File::ALL`]'s order ([`J2File::Inbox`] for a batch too).
    fn files(&self) -> Vec<J2File> {
        let inbox = self.inbox != At::Absent || self.batch != At::Absent;
        J2File::ALL
            .into_iter()
            .filter(|f| match f {
                J2File::Run => self.run != At::Absent,
                J2File::Inbox => inbox,
                J2File::Undo => self.undo != At::Absent,
            })
            .collect()
    }
}

/// Where a round reads the inbox's lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lines {
    None,
    /// The [`BATCH`] that stands, under its id.
    Batch,
    /// The inbox: set aside as a batch first when it is a regular file, else handed in place.
    Inbox(At),
}

/// What one round hands the folder.
#[derive(Debug, Clone, Copy)]
struct Hand {
    run: bool,
    undo: bool,
    lines: Lines,
}

/// A round's failure inside its transaction.
enum RoundError {
    Service(ServiceError),
    SetAside(String),
}

impl From<StateError> for RoundError {
    fn from(e: StateError) -> Self {
        RoundError::Service(e.into())
    }
}

impl From<ServiceError> for RoundError {
    fn from(e: ServiceError) -> Self {
        RoundError::Service(e)
    }
}

/// The rounds' account.
#[derive(Default)]
struct Done {
    rounds: u8,
    cleared: Vec<J2File>,
    kept: Vec<J2File>,
    stuck: Vec<(J2File, String)>,
    batch_cleared: bool,
}

/// The bytes of the files `hand` names, one `lstat` each: what the round's transaction may take.
fn hand_len(dir: &Path, hand: Hand) -> u64 {
    let lines = match hand.lines {
        Lines::None => None,
        Lines::Batch => Some(BATCH),
        Lines::Inbox(_) => Some(J2File::Inbox.name()),
    };
    let run = hand.run.then_some(J2File::Run.name());
    let undo = hand.undo.then_some(J2File::Undo.name());
    [run, lines, undo]
        .into_iter()
        .flatten()
        .filter_map(|name| fs::symlink_metadata(dir.join(name)).ok())
        // a larger file is not read
        .map(|m| m.len().min(FILE_MAX))
        .sum()
}

/// One round: one `FULL` transaction, begun only with room for it (`free`), in which the inbox is
/// set aside, the files read and handed to the folder; after its commit, the settled files removed
/// and `dir` synced.
fn round(
    dir: &Path,
    store: &NodeState,
    folder: &dyn Folder,
    hand: Hand,
    free: &dyn Fn() -> Option<u64>,
    done: &mut Done,
) -> Result<(), Why> {
    if free().is_some_and(|free| !room_for(hand_len(dir, hand), free)) {
        return Err(Why::NoRoom);
    }
    let written = store.write(Durability::Full, |w| {
        let mut found = Found::default();
        if hand.run {
            found.files[J2File::Run.index()] = read_one(&dir.join(J2File::Run.name()), FILE_MAX);
        }
        let lines_at = match hand.lines {
            Lines::None => None,
            Lines::Batch => {
                found.batch = Some(batch_id(dir)?);
                Some(dir.join(BATCH))
            }
            Lines::Inbox(At::File) => {
                found.batch = Some(set_aside(dir)?);
                Some(dir.join(BATCH))
            }
            Lines::Inbox(_) => Some(dir.join(J2File::Inbox.name())),
        };
        if let Some(path) = &lines_at {
            found.files[J2File::Inbox.index()] = read_one(path, FILE_MAX);
        }
        if hand.undo {
            found.files[J2File::Undo.index()] = read_one(&dir.join(J2File::Undo.name()), FILE_MAX);
        }
        let settled = if found.is_empty() {
            Settled::NONE
        } else {
            folder.fold(&found, &Ops::new(w))?
        };
        Ok::<_, RoundError>((found, lines_at, settled))
    });
    let (found, lines_at, settled) = match written {
        Ok(v) => v,
        Err(RoundError::Service(ServiceError::State(StateError::Unavailable(r)))) => {
            return Err(Why::Unavailable(r))
        }
        Err(RoundError::Service(e)) => return Err(Why::Failed(e)),
        Err(RoundError::SetAside(e)) => return Err(Why::SetAside(e)),
    };
    done.rounds += 1;
    // committed: only now are the settled files removed
    let mut removed = false;
    for (file, _) in found.present() {
        if !settled.contains(file) {
            if !done.kept.contains(&file) {
                done.kept.push(file);
            }
            continue;
        }
        let path = match (file, &lines_at) {
            (J2File::Inbox, Some(p)) => p.clone(),
            (f, _) => dir.join(f.name()),
        };
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                done.stuck.push((file, e.to_string()));
                continue;
            }
            _ => {}
        }
        removed = true;
        done.cleared.push(file);
        if file == J2File::Inbox && found.batch.is_some() {
            done.batch_cleared = true;
            // after the batch, never before: a batch that stands always has its id
            let _ = fs::remove_file(dir.join(BATCH_ID));
        }
    }
    if removed {
        // best effort: a removal lost to a power cut hands the same batch, under the same id, at
        // the next start, which the folder's ingest by id absorbs
        let _ = fsync_dir(dir);
    }
    Ok(())
}

/// The inbox set aside as a [`BATCH`] (the replay rule), inside the round's transaction and before
/// any of it is read: a fresh id written beside it first ([`BATCH_ID`], atomically, synced), then
/// the inbox renamed and the directory synced, so the rename stands before the write commits.
/// Whatever happens after, the batch comes back byte-for-byte under this id, and the hook, which
/// writes `inbox` afresh at the next exit, never touches it. Called only with no batch standing
/// (the first round finds none, the second runs once the first cleared it).
fn set_aside(dir: &Path) -> Result<BatchId, RoundError> {
    let id = BatchId::mint().map_err(|e| RoundError::SetAside(e.to_string()))?;
    write_batch_id(dir, id)?;
    fs::rename(dir.join(J2File::Inbox.name()), dir.join(BATCH))
        .map_err(|e| RoundError::SetAside(format!("its rename: {e}")))?;
    fsync_dir(dir).map_err(|e| RoundError::SetAside(format!("{e:#}")))?;
    Ok(id)
}

/// The id of the [`BATCH`] that stands, as [`set_aside`] wrote it before the rename. A batch with
/// no readable id, which only a hand outside the fold leaves, gets a fresh one now, before any of
/// it is handed.
fn batch_id(dir: &Path) -> Result<BatchId, RoundError> {
    if let Some(Content::Bytes(b)) = read_one(&dir.join(BATCH_ID), BATCH_ID_MAX) {
        if let Some(id) = BatchId::parse(&b) {
            return Ok(id);
        }
    }
    let id = BatchId::mint().map_err(|e| RoundError::SetAside(e.to_string()))?;
    write_batch_id(dir, id)?;
    Ok(id)
}

fn write_batch_id(dir: &Path, id: BatchId) -> Result<(), RoundError> {
    atomic_write(&dir.join(BATCH_ID), format!("{id}\n").as_bytes(), 0o600)
        .map_err(|e| RoundError::SetAside(format!("{e:#}")))
}

/// One file as it stands (§3 J2): `None` when absent; a regular file of at most `cap` read once
/// (opened with `O_NOFOLLOW` and `O_NONBLOCK`, read to at most one byte past the cap); a larger one
/// [`Content::TooLarge`], unread; anything else at the path, or a read that fails,
/// [`Content::Unreadable`].
fn read_one(path: &Path, cap: u64) -> Option<Content> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) => return Some(Content::Unreadable(format!("its stat failed: {e}"))),
    };
    if !meta.file_type().is_file() {
        return Some(Content::Unreadable("not a regular file".into()));
    }
    if meta.len() > cap {
        return Some(Content::TooLarge(meta.len()));
    }
    let opened = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match opened {
        Ok(f) => f,
        // removed between the stat and the open
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) => return Some(Content::Unreadable(format!("its open failed: {e}"))),
    };
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    match file.take(cap + 1).read_to_end(&mut bytes) {
        // it grew past the cap between the stat and the read
        Ok(n) if n as u64 > cap => Some(Content::TooLarge(n as u64)),
        Ok(_) => Some(Content::Bytes(bytes)),
        Err(e) => Some(Content::Unreadable(format!("its read failed: {e}"))),
    }
}

/// `state/heal/` at [`DIR_MODE`] (§5.1's path table; J8): created when absent (its parent
/// `state/` too, as the daemon's umask makes it), its mode reset when it differs; anything else in
/// its place (a link is never followed) is an error, and nothing is folded. [`fold_at_start`]
/// calls it; Layer 9's start step, which writes its run marker there before `state::start`, may
/// call it first (idempotent: one `lstat` when the directory stands at its mode).
pub fn prepare_dir(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_dir() => {
            if m.permissions().mode() & 0o7777 != DIR_MODE {
                fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE))?;
            }
            Ok(())
        }
        Ok(_) => Err(io::Error::other("not a directory")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                fs::create_dir_all(parent)?;
            }
            match fs::DirBuilder::new().mode(DIR_MODE).create(dir) {
                Ok(()) => fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE)),
                // made between the stat and the create
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => prepare_dir_again(dir),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

/// [`prepare_dir`] once more, for a directory made by someone else between its `stat` and its
/// create: never a loop.
fn prepare_dir_again(dir: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(dir)?;
    if !m.file_type().is_dir() {
        return Err(io::Error::other("not a directory"));
    }
    if m.permissions().mode() & 0o7777 != DIR_MODE {
        fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::service::{Record, StateService, MAX_LIMIT};
    use mesh111::keys::ModeS;
    use std::ffi::OsString;
    use std::os::unix::fs::{symlink, MetadataExt};
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use zeroize::Zeroizing;

    /// The fake of Layer 9's shell hook (row D4's fixture).
    const HOOK: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/l8-D4/heal-hook.sh"
    );

    /// The fake folder's namespaces: one record per file, one per inbox line.
    const FILES_NS: &str = "heal/j2";
    const EXITS_NS: &str = "heal/exits";

    fn keys() -> ModeS {
        ModeS::new(Zeroizing::new([9u8; 32]), [0x4a; 32])
    }

    fn store(root: &Path) -> Arc<NodeState> {
        Arc::new(NodeState::new(root, &keys()))
    }

    /// A scratch root with `state/heal/` made as the start makes it.
    fn root() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let d = dir(t.path());
        prepare_dir(&d).unwrap();
        (t, d)
    }

    fn seed(dir: &Path, file: J2File, bytes: &[u8]) {
        fs::write(dir.join(file.name()), bytes).unwrap();
        fs::set_permissions(dir.join(file.name()), fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// One daemon exit through the fake hook: `code` the exit status, or `-1` and `signal`.
    fn hook(dir: &Path, code: &str, signal: &str) {
        let st = Command::new("sh")
            .arg(HOOK)
            .arg(dir)
            .arg(code)
            .arg(signal)
            .status()
            .unwrap();
        assert!(st.success(), "the hook exits 0 whatever happens");
    }

    fn mode(p: &Path) -> u32 {
        fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut n: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        n.sort();
        n
    }

    /// Every regular file of a directory, with its bytes.
    type Snapshot = Vec<(OsString, Vec<u8>)>;

    /// Every regular file in `dir` with its bytes: what a crash at that moment leaves.
    fn snapshot(dir: &Path) -> Snapshot {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_type().unwrap().is_file())
            .map(|e| (e.file_name(), fs::read(e.path()).unwrap()))
            .collect()
    }

    fn restore(dir: &Path, snap: &[(OsString, Vec<u8>)]) {
        for (name, bytes) in snap {
            fs::write(dir.join(name), bytes).unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    /// How a line of the inbox reads to the fake folder (Layer 9 §3.3 rule 5's first table,
    /// reduced): a clean exit, the store verb's status 75 (recorded, never a crash), or a crash.
    fn class_of(line: &[u8]) -> &'static str {
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        let has = |f: &[u8]| fields.contains(&f);
        if has(b"code=75") {
            "store_verb"
        } else if has(b"result=success") || (has(b"result=exit") && has(b"code=0")) {
            "clean"
        } else {
            "crash"
        }
    }

    /// The fake of Layer 9's folder (G13 (7): "a fake Layer 9 writer"), keyed as [`Folder`]'s doc
    /// asks: the marker and the undo record one record each in `heal/j2` by their names (put);
    /// a batch one record there (`inbox-<batch>`) and each of its lines one record in
    /// `heal/exits` (`<batch>-<index>`, in the state its class names), by ingest; it settles
    /// `settles`. It records each call, what it was handed, whether the files stood while it
    /// wrote (the clear comes after the commit) and, when asked, a snapshot of the directory
    /// as the commit finds it.
    struct Fake {
        dir: PathBuf,
        settles: Settled,
        /// `Some`: [`Folder::wants`] takes only a start where one of these stands.
        takes: Option<Settled>,
        calls: AtomicUsize,
        on_disk_while_folding: AtomicUsize,
        set_aside_while_folding: AtomicBool,
        seen: Mutex<Vec<Found>>,
        snap: Mutex<Option<Snapshot>>,
        snap_first: bool,
        fail_after_write: bool,
    }

    impl Fake {
        fn new(dir: &Path, settles: Settled) -> Fake {
            Fake {
                dir: dir.to_path_buf(),
                settles,
                takes: None,
                calls: AtomicUsize::new(0),
                on_disk_while_folding: AtomicUsize::new(0),
                set_aside_while_folding: AtomicBool::new(false),
                seen: Mutex::new(Vec::new()),
                snap: Mutex::new(None),
                snap_first: false,
                fail_after_write: false,
            }
        }

        fn batches(&self) -> Vec<BatchId> {
            let seen = self.seen.lock().unwrap();
            seen.iter().filter_map(Found::batch).collect()
        }
    }

    impl Folder for Fake {
        fn wants(&self, standing: &[J2File]) -> bool {
            self.takes
                .is_none_or(|t| standing.iter().any(|f| t.contains(*f)))
        }

        fn fold(&self, found: &Found, ops: &Ops<'_>) -> Result<Settled, ServiceError> {
            if self.calls.fetch_add(1, SeqCst) == 0 && self.snap_first {
                *self.snap.lock().unwrap() = Some(snapshot(&self.dir));
            }
            self.seen.lock().unwrap().push(found.clone());
            for (file, content) in found.present() {
                let at = match (file, found.batch()) {
                    (J2File::Inbox, Some(_)) => self.dir.join(BATCH),
                    (f, _) => self.dir.join(f.name()),
                };
                if fs::symlink_metadata(at).is_ok() {
                    self.on_disk_while_folding.fetch_add(1, SeqCst);
                }
                if file == J2File::Inbox
                    && found.batch().is_some()
                    && !self.dir.join("inbox").exists()
                {
                    self.set_aside_while_folding.store(true, SeqCst);
                }
                let Content::Bytes(bytes) = content else {
                    continue;
                };
                if file != J2File::Inbox {
                    ops.put(FILES_NS, file.name(), "folded", bytes)?;
                    continue;
                }
                let batch = found
                    .batch()
                    .ok_or(ServiceError::Invalid("an inbox read with no batch"))?;
                ops.ingest(FILES_NS, &format!("inbox-{batch}"), "folded", bytes)?;
                let lines = bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty());
                for (i, line) in lines.enumerate() {
                    ops.ingest(EXITS_NS, &format!("{batch}-{i}"), class_of(line), line)?;
                }
            }
            if self.fail_after_write {
                return Err(ServiceError::Invalid(
                    "the fake folder refused after its write",
                ));
            }
            Ok(self.settles)
        }
    }

    fn all(store: &Arc<NodeState>, ns: &str, state: Option<&str>) -> Vec<Record> {
        let s = StateService::of(Arc::clone(store));
        let mut out = Vec::new();
        let mut after = None;
        loop {
            let page = s.list(ns, state, after, MAX_LIMIT).unwrap();
            out.extend(page.items);
            match page.next_after_seq {
                Some(n) => after = Some(n),
                None => return out,
            }
        }
    }

    fn record(store: &Arc<NodeState>, id: &str) -> Option<Record> {
        StateService::of(Arc::clone(store))
            .get(FILES_NS, id)
            .unwrap()
    }

    #[test]
    fn the_files_are_folded_into_heal_and_cleared_after_the_commit() {
        let (t, d) = root();
        let run = br#"{"schema":1,"boot_id":"-","release":"0.9.0","clean":false,"starts":3}"#;
        let inbox =
            b"v1 boot=- result=exit code=1 signal=-\nv1 boot=- result=signal code=- signal=9\n";
        let undo = br#"{"schema":1,"phase":"armed","snapshot":"AAAA"}"#;
        seed(&d, J2File::Run, run);
        seed(&d, J2File::Inbox, inbox);
        seed(&d, J2File::Undo, undo);
        let st = store(t.path());
        let mut fake = Fake::new(&d, Settled::ALL);
        fake.snap_first = true;

        let out = fold(&d, &st, Some(&fake));

        let Outcome::Folded {
            rounds,
            cleared,
            kept,
            stuck,
            later,
        } = out
        else {
            panic!("folded: {out:?}");
        };
        assert_eq!(rounds, 1);
        assert_eq!(cleared, J2File::ALL.to_vec());
        assert!(kept.is_empty() && stuck.is_empty() && later.is_none());
        assert_eq!(fake.calls.load(SeqCst), 1);
        assert_eq!(
            fake.on_disk_while_folding.load(SeqCst),
            3,
            "the files stand while the folder writes: the clear comes after the commit"
        );
        assert!(
            fake.set_aside_while_folding.load(SeqCst),
            "the inbox was set aside before it was read"
        );
        let snap = fake.snap.lock().unwrap().clone().unwrap();
        let mut at_commit: Vec<String> = snap
            .iter()
            .map(|(n, _)| n.to_string_lossy().into_owned())
            .collect();
        at_commit.sort();
        assert_eq!(at_commit, [BATCH, BATCH_ID, "run", "undo"]);
        let batches = fake.batches();
        assert_eq!(batches.len(), 1);
        let id_file = &snap.iter().find(|(n, _)| n == BATCH_ID).unwrap().1;
        assert_eq!(id_file, format!("{}\n", batches[0]).as_bytes());
        assert!(names(&d).is_empty(), "every file cleared: {:?}", names(&d));
        assert_eq!(mode(&d), DIR_MODE, "state/heal/ stays 0700");
        assert_eq!(st.status().reason, None);
        drop(st);

        // committed: a store reopened with the key reads every byte
        let again = store(t.path());
        for (id, bytes) in [
            ("run".to_string(), &run[..]),
            (format!("inbox-{}", batches[0]), &inbox[..]),
            ("undo".to_string(), &undo[..]),
        ] {
            let rec = record(&again, &id).expect("the file's record");
            assert_eq!(rec.body, bytes, "{id}: the bytes as read");
        }
        assert_eq!(all(&again, EXITS_NS, Some("crash")).len(), 2);
    }

    #[test]
    fn with_the_store_unopenable_the_files_stay_and_the_reason_says_so() {
        let inbox = b"v1 boot=- result=exit code=1 signal=-\n";
        let run = br#"{"schema":1,"clean":false,"starts":0}"#;

        // a damaged file (not a store this node's key opens)
        let (t, d) = root();
        seed(&d, J2File::Inbox, inbox);
        seed(&d, J2File::Run, run);
        fs::create_dir_all(t.path().join("node")).unwrap();
        fs::write(t.path().join("node/state.db"), vec![0x5a; 8192]).unwrap();
        let st = store(t.path());
        let fake = Fake::new(&d, Settled::ALL);
        let out = fold(&d, &st, Some(&fake));
        let Outcome::Kept(Why::Unavailable(reason)) = &out else {
            panic!("kept with the reason: {out:?}");
        };
        assert!(reason.is_sticky());
        assert_eq!(fake.calls.load(SeqCst), 0, "the folder is never called");
        assert_eq!(fs::read(d.join("inbox")).unwrap(), inbox, "the inbox stays");
        assert_eq!(fs::read(d.join("run")).unwrap(), run, "the marker stays");
        assert_eq!(names(&d), ["inbox", "run"], "nothing set aside");
        let status = st.status();
        assert_eq!(status.state, crate::daemon::state::StoreState::Unavailable);
        assert_eq!(
            status.reason.as_deref(),
            Some(reason.to_string().as_str()),
            "node_state.reason names it"
        );
        assert_eq!(
            fs::read(t.path().join("node/state.db")).unwrap(),
            vec![0x5a; 8192],
            "a refused open writes nothing"
        );

        // no key (Mode T, no identity)
        let (t, d) = root();
        seed(&d, J2File::Inbox, inbox);
        let st = Arc::new(NodeState::without_key(t.path(), "no identity is loaded"));
        let out = fold(&d, &st, Some(&fake));
        assert!(
            matches!(out, Outcome::Kept(Why::Unavailable(Reason::NoKey(_)))),
            "{out:?}"
        );
        assert_eq!(fs::read(d.join("inbox")).unwrap(), inbox);
        assert_eq!(names(&d), ["inbox"], "nothing set aside");
        let reason = st.status().reason.expect("the reason");
        assert!(reason.contains("no identity is loaded"), "{reason}");
        assert!(!t.path().join("node").exists(), "nothing written");
    }

    #[test]
    fn three_hundred_runs_of_the_fake_hook_leave_256_lines() {
        let (t, d) = root();
        for i in 0..300u32 {
            // codes 0..=254 and every tenth exit a signal: no line repeats a neighbour's
            if i % 10 == 9 {
                hook(&d, "-1", &(i % 31 + 1).to_string());
            } else {
                hook(&d, &(i % 255).to_string(), "");
            }
        }
        let inbox = fs::read(d.join("inbox")).unwrap();
        let lines: Vec<&[u8]> = inbox
            .split(|&b| b == b'\n')
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(lines.len(), 256, "the newest 256");
        assert_eq!(inbox.last(), Some(&b'\n'));
        assert_eq!(mode(&d.join("inbox")), 0o600);
        // the newest kept: run 299 (a signal) last, run 44 first
        let last = String::from_utf8(lines[255].to_vec()).unwrap();
        assert!(last.ends_with(" result=signal code=- signal=21"), "{last}");
        let first = String::from_utf8(lines[0].to_vec()).unwrap();
        assert!(first.ends_with(" result=exit code=44 signal=-"), "{first}");
        for line in &lines {
            let s = std::str::from_utf8(line).unwrap();
            assert!(line.len() <= 96, "within the 96 B bound: {s}");
            let f: Vec<&str> = s.split(' ').collect();
            assert_eq!(f.len(), 5, "no free text: {s}");
            assert_eq!(f[0], "v1");
            let boot = f[1].strip_prefix("boot=").unwrap();
            assert!(
                boot == "-" || (boot.len() == 32 && boot.bytes().all(|b| b.is_ascii_hexdigit())),
                "{s}"
            );
            assert!(matches!(f[2], "result=exit" | "result=signal"), "{s}");
            assert!(
                f[3].starts_with("code=") && f[4].starts_with("signal="),
                "{s}"
            );
        }
        assert_eq!(names(&d), ["inbox"], "no temp file left");

        // folded: the 256 lines in heal/, the inbox cleared
        let st = store(t.path());
        let fake = Fake::new(&d, Settled::ALL);
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Folded { .. }));
        assert_eq!(all(&st, EXITS_NS, None).len(), 256);
        assert!(names(&d).is_empty());
    }

    #[test]
    fn three_hundred_runs_with_the_store_unopenable_still_leave_256_lines() {
        let (t, d) = root();
        let st = Arc::new(NodeState::without_key(t.path(), "no identity is loaded"));
        let fake = Fake::new(&d, Settled::ALL);
        // a crash loop: each exit witnessed, each start's fold kept by the closed store
        for i in 0..300u32 {
            hook(&d, &(i % 200 + 1).to_string(), "");
            if i % 50 == 0 {
                assert!(matches!(
                    fold(&d, &st, Some(&fake)),
                    Outcome::Kept(Why::Unavailable(_))
                ));
            }
        }
        let inbox = fs::read(d.join("inbox")).unwrap();
        assert_eq!(inbox.iter().filter(|&&b| b == b'\n').count(), 256);
        assert!(inbox.len() <= 256 * 97, "bounded: {} B", inbox.len());
        assert_eq!(names(&d), ["inbox"], "never set aside");
    }

    #[test]
    fn status_75_is_recorded_with_its_code_and_never_counted_as_a_crash() {
        let (t, d) = root();
        hook(&d, "1", "");
        hook(&d, "75", "");
        hook(&d, "-1", "9");
        hook(&d, "0", "");
        hook(&d, "75", "");
        let inbox = fs::read_to_string(d.join("inbox")).unwrap();
        let lines: Vec<&str> = inbox.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(
            lines[1].ends_with(" result=exit code=75 signal=-"),
            "{}",
            lines[1]
        );
        assert!(
            lines[4].ends_with(" result=exit code=75 signal=-"),
            "{}",
            lines[4]
        );

        let st = store(t.path());
        let fake = Fake::new(&d, Settled::ALL);
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Folded { .. }));
        let verbs = all(&st, EXITS_NS, Some("store_verb"));
        assert_eq!(verbs.len(), 2, "both status-75 exits recorded");
        for r in &verbs {
            let body = std::str::from_utf8(&r.body).unwrap();
            assert!(
                body.ends_with(" result=exit code=75 signal=-"),
                "with its code: {body}"
            );
        }
        let crashes = all(&st, EXITS_NS, Some("crash"));
        assert_eq!(crashes.len(), 2, "code 1 and signal 9 only");
        assert!(crashes
            .iter()
            .all(|r| !std::str::from_utf8(&r.body).unwrap().contains("code=75")));
        assert_eq!(all(&st, EXITS_NS, Some("clean")).len(), 1);
    }

    #[test]
    fn the_fake_hook_writes_no_free_text_and_nothing_without_its_directory() {
        let (t, d) = root();
        hook(&d, "abc", "");
        hook(&d, "1234", "");
        hook(&d, "-1", "x; rm -rf /");
        hook(&d, "-1", "");
        hook(&d, "", "");
        let inbox = fs::read_to_string(d.join("inbox")).unwrap();
        let tails: Vec<&str> = inbox
            .lines()
            .map(|l| l.split_once(' ').unwrap().1.split_once(' ').unwrap().1)
            .collect();
        assert_eq!(
            tails,
            [
                "result=exit code=- signal=-",
                "result=exit code=- signal=-",
                "result=signal code=- signal=-",
                "result=signal code=- signal=-",
                "result=exit code=- signal=-",
            ]
        );
        let missing = t.path().join("no-such-dir");
        hook(&missing, "1", "");
        assert!(!missing.exists(), "the hook never creates its directory");
    }

    /// Row D4's review, finding 1: a crash between the commit and the clear, then the hook's line
    /// for that very exit. The replay hands the batch byte-for-byte under its id (its lines
    /// ingested once) and the hook's new line in a second round: each exit recorded once, the
    /// oldest first.
    #[test]
    fn a_replay_after_a_crash_before_the_clear_records_each_exit_once() {
        let (t, d) = root();
        hook(&d, "1", "");
        hook(&d, "-1", "9");
        hook(&d, "1", "");
        seed(&d, J2File::Run, br#"{"clean":false}"#);
        let st = store(t.path());
        let mut fake = Fake::new(&d, Settled::ALL);
        fake.snap_first = true;
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Folded { .. }));
        assert_eq!(all(&st, EXITS_NS, None).len(), 3);
        let first_batch = fake.batches()[0];

        // the crash: the files as the commit found them, then the hook's line for that exit
        let at_commit = fake.snap.lock().unwrap().clone().unwrap();
        restore(&d, &at_commit);
        hook(&d, "1", "");
        assert_eq!(names(&d), ["inbox", BATCH, BATCH_ID, "run"]);
        assert_eq!(
            fs::read_to_string(d.join("inbox")).unwrap().lines().count(),
            1,
            "the hook never touches the batch: a new inbox"
        );

        let fake = Fake::new(&d, Settled::ALL);
        let out = fold(&d, &st, Some(&fake));
        let Outcome::Folded {
            rounds,
            cleared,
            kept,
            later,
            ..
        } = out
        else {
            panic!("{out:?}");
        };
        assert_eq!(rounds, 2, "the batch, then the newer inbox");
        assert_eq!(cleared, [J2File::Run, J2File::Inbox, J2File::Inbox]);
        assert!(kept.is_empty() && later.is_none());
        let batches = fake.batches();
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0], first_batch, "the replay comes under its id");
        assert_ne!(batches[1], first_batch);
        let seen = fake.seen.lock().unwrap();
        assert!(seen[0].get(J2File::Run).is_some() && seen[1].get(J2File::Run).is_none());
        drop(seen);

        let exits = all(&st, EXITS_NS, None);
        assert_eq!(exits.len(), 4, "three exits once, and the new one");
        let newest = exits.iter().max_by_key(|r| r.seq).unwrap();
        assert_eq!(newest.id, format!("{}-0", batches[1]), "the oldest first");
        assert_eq!(all(&st, EXITS_NS, Some("crash")).len(), 4);
        assert!(names(&d).is_empty(), "{:?}", names(&d));
    }

    /// The same bytes at two starts are two batches: a crash loop whose every exit writes the same
    /// line (one boot, one code) counts each crash.
    #[test]
    fn identical_inboxes_at_two_starts_are_two_batches() {
        let (t, d) = root();
        let st = store(t.path());
        let mut bytes = Vec::new();
        for _ in 0..3 {
            hook(&d, "1", "");
            let now = fs::read(d.join("inbox")).unwrap();
            if !bytes.is_empty() {
                assert_eq!(now, bytes, "the same line each time");
            }
            bytes = now;
            let fake = Fake::new(&d, Settled::ALL);
            assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Folded { .. }));
        }
        assert_eq!(all(&st, EXITS_NS, Some("crash")).len(), 3, "three crashes");
        assert_eq!(all(&st, FILES_NS, None).len(), 3, "three batches");
    }

    /// Row D4's review, finding 2: with only the marker standing (it outlives the run) a folder
    /// with nothing to write declines, and the store is not opened.
    #[test]
    fn a_folder_that_declines_what_stands_leaves_the_store_closed() {
        let (t, d) = root();
        seed(&d, J2File::Run, br#"{"clean":false}"#);
        let st = store(t.path());
        let mut fake = Fake::new(&d, Settled::NONE);
        fake.takes = Some(Settled::NONE.with(J2File::Inbox));
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Declined));
        assert_eq!(fake.calls.load(SeqCst), 0);
        assert!(!st.is_open(), "the store is not opened");
        assert!(!t.path().join("node").exists(), "no store file written");
        assert_eq!(names(&d), ["run"]);

        // an exit to fold: taken, and the marker handed with it
        hook(&d, "1", "");
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Folded { .. }));
        assert_eq!(fake.calls.load(SeqCst), 1);
        assert!(fake.seen.lock().unwrap()[0].get(J2File::Run).is_some());
    }

    #[test]
    fn nothing_present_reads_nothing_and_writes_nothing() {
        let (t, d) = root();
        let st = store(t.path());
        let fake = Fake::new(&d, Settled::ALL);
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Nothing));
        assert_eq!(fake.calls.load(SeqCst), 0);
        assert!(!st.is_open(), "the store is not opened");
        assert!(!t.path().join("node").exists(), "no store file written");
        assert!(names(&d).is_empty(), "no file written");

        // a batch's id left alone (a crash after the batch's removal) is not a file to fold
        fs::write(d.join(BATCH_ID), b"0123\n").unwrap();
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Nothing));
        assert_eq!(fs::read(d.join(BATCH_ID)).unwrap(), b"0123\n");
        assert!(!st.is_open());
    }

    #[test]
    fn with_no_folder_registered_nothing_is_read_and_the_files_stay() {
        let (t, d) = root();
        seed(
            &d,
            J2File::Inbox,
            b"v1 boot=- result=exit code=1 signal=-\n",
        );
        let st = store(t.path());
        assert!(matches!(fold(&d, &st, None), Outcome::NoFolder));
        assert_eq!(names(&d), ["inbox"]);
        assert!(!t.path().join("node").exists(), "the store is not opened");
    }

    #[test]
    fn a_folder_error_rolls_back_and_the_batch_comes_back_under_its_id() {
        let (t, d) = root();
        let inbox = b"v1 boot=- result=exit code=1 signal=-\n";
        seed(&d, J2File::Inbox, inbox);
        seed(&d, J2File::Undo, b"{}");
        let st = store(t.path());
        let mut fake = Fake::new(&d, Settled::ALL);
        fake.fail_after_write = true;
        let out = fold(&d, &st, Some(&fake));
        assert!(
            matches!(out, Outcome::Kept(Why::Failed(ServiceError::Invalid(_)))),
            "{out:?}"
        );
        assert_eq!(fake.calls.load(SeqCst), 1);
        assert!(all(&st, FILES_NS, None).is_empty(), "rolled back");
        assert!(all(&st, EXITS_NS, None).is_empty(), "rolled back");
        assert_eq!(names(&d), [BATCH, BATCH_ID, "undo"], "set aside, kept");
        assert_eq!(fs::read(d.join(BATCH)).unwrap(), inbox, "byte-for-byte");
        assert_eq!(st.status().reason, None, "the store itself is fine");
        let failed = fake.batches()[0];

        // the next start folds the batch, under the same id, once
        let fake = Fake::new(&d, Settled::ALL);
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Folded { .. }));
        assert_eq!(fake.batches(), [failed]);
        assert_eq!(all(&st, EXITS_NS, None).len(), 1);
        assert!(names(&d).is_empty());
    }

    #[test]
    fn a_batch_without_its_id_gets_one_before_it_is_handed() {
        let (t, d) = root();
        fs::write(d.join(BATCH), b"v1 boot=- result=exit code=3 signal=-\n").unwrap();
        fs::write(d.join(BATCH_ID), b"not an id\n").unwrap();
        let st = store(t.path());
        let mut fake = Fake::new(&d, Settled::ALL);
        fake.snap_first = true;
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Folded { .. }));
        let id = fake.batches()[0];
        let snap = fake.snap.lock().unwrap().clone().unwrap();
        let written = &snap.iter().find(|(n, _)| n == BATCH_ID).unwrap().1;
        assert_eq!(
            written,
            format!("{id}\n").as_bytes(),
            "written before it was handed"
        );
        assert_eq!(all(&st, EXITS_NS, None).len(), 1);
        assert!(names(&d).is_empty());
    }

    #[test]
    fn only_the_files_the_folder_settles_are_cleared() {
        let (t, d) = root();
        seed(&d, J2File::Run, b"{\"clean\":false}");
        seed(
            &d,
            J2File::Inbox,
            b"v1 boot=- result=exit code=1 signal=-\n",
        );
        seed(&d, J2File::Undo, b"{\"phase\":\"blocked\"}");
        let st = store(t.path());
        let fake = Fake::new(&d, Settled::NONE.with(J2File::Inbox));
        let out = fold(&d, &st, Some(&fake));
        let Outcome::Folded { cleared, kept, .. } = out else {
            panic!("{out:?}");
        };
        assert_eq!(cleared, [J2File::Inbox]);
        assert_eq!(kept, [J2File::Run, J2File::Undo]);
        assert_eq!(names(&d), ["run", "undo"], "the batch and its id gone");

        // the next start hands what stays: one record each, nothing written twice
        let before = all(&st, FILES_NS, None);
        let out = fold(&d, &st, Some(&fake));
        assert!(matches!(out, Outcome::Folded { rounds: 1, .. }), "{out:?}");
        let after = all(&st, FILES_NS, None);
        assert_eq!(after.len(), before.len());
        assert_eq!(names(&d), ["run", "undo"]);
    }

    #[test]
    fn a_batch_left_unsettled_holds_the_newer_inbox_behind_it() {
        let (t, d) = root();
        hook(&d, "1", "");
        let st = store(t.path());
        let keep = Fake::new(&d, Settled::NONE);
        assert!(matches!(fold(&d, &st, Some(&keep)), Outcome::Folded { .. }));
        assert_eq!(names(&d), [BATCH, BATCH_ID]);
        hook(&d, "2", "");
        let out = fold(&d, &st, Some(&keep));
        let Outcome::Folded { rounds, kept, .. } = out else {
            panic!("{out:?}");
        };
        assert_eq!(rounds, 1, "the newer inbox is not handed");
        assert_eq!(kept, [J2File::Inbox]);
        assert_eq!(names(&d), ["inbox", BATCH, BATCH_ID]);
        assert_eq!(keep.batches().len(), 2);
        assert_eq!(keep.batches()[0], keep.batches()[1], "the same batch again");
    }

    #[test]
    fn a_file_over_the_cap_is_not_read_and_a_link_is_never_followed() {
        let (t, d) = root();
        let big = fs::File::create(d.join("inbox")).unwrap();
        big.set_len(FILE_MAX + 1).unwrap();
        let secret = t.path().join("elsewhere");
        fs::write(&secret, b"not a J2 file").unwrap();
        symlink(&secret, d.join("run")).unwrap();

        // handed as found; settled only what the folder says, the link's target untouched
        let st = store(t.path());
        let fake = Fake::new(&d, Settled::NONE);
        let out = fold(&d, &st, Some(&fake));
        assert!(matches!(out, Outcome::Folded { .. }), "{out:?}");
        let seen = fake.seen.lock().unwrap()[0].clone();
        assert_eq!(
            seen.get(J2File::Inbox),
            Some(&Content::TooLarge(FILE_MAX + 1))
        );
        assert!(seen.batch().is_some(), "a regular file is set aside");
        assert!(matches!(
            seen.get(J2File::Run),
            Some(Content::Unreadable(_))
        ));
        assert_eq!(seen.get(J2File::Undo), None);
        assert!(all(&st, FILES_NS, None).is_empty(), "nothing of them read");
        assert!(fs::symlink_metadata(d.join("run")).unwrap().is_symlink());
        assert_eq!(fs::read(&secret).unwrap(), b"not a J2 file");

        // an inbox that is not a regular file is handed in place, never set aside
        let (t, d) = root();
        symlink(&secret, d.join("inbox")).unwrap();
        let st = store(t.path());
        let fake = Fake::new(&d, Settled::ALL);
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Folded { .. }));
        let seen = fake.seen.lock().unwrap()[0].clone();
        assert!(matches!(
            seen.get(J2File::Inbox),
            Some(Content::Unreadable(_))
        ));
        assert_eq!(seen.batch(), None);
        assert!(names(&d).is_empty(), "the link removed, settled");
        assert_eq!(fs::read(&secret).unwrap(), b"not a J2 file");

        // at the cap exactly: read whole
        let at = fs::File::create(d.join("undo")).unwrap();
        at.set_len(FILE_MAX).unwrap();
        assert!(matches!(
            read_one(&d.join("undo"), FILE_MAX),
            Some(Content::Bytes(b)) if b.len() as u64 == FILE_MAX
        ));
    }

    #[test]
    fn a_batch_id_reads_back_as_written() {
        let id = BatchId::from_bytes([0xa5; 16]);
        let text = format!("{id}\n");
        assert_eq!(text, format!("{}\n", "a5".repeat(16)));
        assert_eq!(BatchId::parse(text.as_bytes()), Some(id));
        assert_eq!(BatchId::parse(&text.as_bytes()[..32]), Some(id));
        assert_eq!(BatchId::parse(text.to_uppercase().as_bytes()), None);
        assert_eq!(BatchId::parse(b"a5a5\n"), None);
        assert_ne!(BatchId::mint().unwrap(), BatchId::mint().unwrap());
    }

    #[test]
    fn a_round_the_disk_has_no_room_for_is_not_begun() {
        let (t, d) = root();
        let line = b"v1 boot=- result=exit code=1 signal=-\n";
        seed(&d, J2File::Inbox, line);
        seed(&d, J2File::Undo, &[b'u'; 8192]);
        let st = store(t.path());
        let fake = Fake::new(&d, Settled::ALL);
        // three times the two files, and 4 MiB
        let needs = 3 * (line.len() as u64 + 8192) + (4 << 20);
        let r = fold_within(&d, &st, Some(&fake), &|| Some(needs - 1));
        assert!(matches!(r, Outcome::Kept(Why::NoRoom)), "{r:?}");
        assert_eq!(fake.calls.load(SeqCst), 0);
        assert_eq!(names(&d), ["inbox", "undo"], "nothing set aside");
        assert!(!st.is_open(), "the store not opened");
        // a batch that fits before a newer inbox that does not: the inbox waits
        fs::rename(d.join("undo"), d.join(BATCH)).unwrap();
        seed(&d, J2File::Inbox, &[b'i'; 16384]);
        let r = fold_within(&d, &st, Some(&fake), &|| Some(3 * 8192 + (4 << 20)));
        let Outcome::Folded { rounds, later, .. } = r else {
            panic!("{r:?}");
        };
        assert_eq!(rounds, 1);
        assert!(matches!(later, Some(Why::NoRoom)), "{later:?}");
        assert_eq!(names(&d), ["inbox"]);
        // with the disk's own figure it goes
        assert!(matches!(fold(&d, &st, Some(&fake)), Outcome::Folded { .. }));
        assert!(names(&d).is_empty());
    }

    /// The start's floor: with nothing to fold the disk is not asked, else once per round.
    #[test]
    fn the_free_space_is_asked_only_as_a_round_begins() {
        let (t, d) = root();
        let st = store(t.path());
        let asked = AtomicUsize::new(0);
        let free = || {
            asked.fetch_add(1, SeqCst);
            None
        };
        let fake = Fake::new(&d, Settled::ALL);
        let nothing = fold_within(&d, &st, Some(&fake), &free);
        assert!(matches!(nothing, Outcome::Nothing), "{nothing:?}");
        seed(&d, J2File::Run, b"v1\n");
        let r = fold_within(&d, &st, None, &free);
        assert!(matches!(r, Outcome::NoFolder), "{r:?}");
        let mut declines = Fake::new(&d, Settled::ALL);
        declines.takes = Some(Settled::NONE);
        let r = fold_within(&d, &st, Some(&declines), &free);
        assert!(matches!(r, Outcome::Declined), "{r:?}");
        assert_eq!(asked.load(SeqCst), 0);
        // a batch and a newer inbox: two rounds
        seed(
            &d,
            J2File::Inbox,
            b"v1 boot=- result=exit code=1 signal=-\n",
        );
        fs::rename(d.join("inbox"), d.join(BATCH)).unwrap();
        seed(
            &d,
            J2File::Inbox,
            b"v1 boot=- result=exit code=2 signal=-\n",
        );
        let r = fold_within(&d, &st, Some(&fake), &free);
        assert!(matches!(r, Outcome::Folded { rounds: 2, .. }), "{r:?}");
        assert_eq!(asked.load(SeqCst), 2);
    }

    #[test]
    fn state_heal_is_made_0700() {
        let t = tempfile::tempdir().unwrap();
        // absent, with its parent: made
        let d = dir(t.path());
        prepare_dir(&d).unwrap();
        assert_eq!(mode(&d), DIR_MODE);
        // another mode: reset
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        let ino = fs::metadata(&d).unwrap().ino();
        prepare_dir(&d).unwrap();
        assert_eq!(mode(&d), DIR_MODE);
        assert_eq!(fs::metadata(&d).unwrap().ino(), ino, "the same directory");
        // a file or a link in its place: refused, never followed
        let t2 = tempfile::tempdir().unwrap();
        let d2 = dir(t2.path());
        fs::create_dir_all(d2.parent().unwrap()).unwrap();
        fs::write(&d2, b"").unwrap();
        assert!(prepare_dir(&d2).is_err());
        fs::remove_file(&d2).unwrap();
        let target = t2.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&target, &d2).unwrap();
        assert!(prepare_dir(&d2).is_err());
        assert_eq!(mode(&target), 0o755, "the link's target untouched");
    }

    #[test]
    fn the_start_prepares_the_directory_and_layer_9_registers_its_folder() {
        // `fold_at_start` makes `state/heal/` 0700 whatever else it finds (with no J2 file here,
        // it reads nothing more and writes nothing)
        let t = tempfile::tempdir().unwrap();
        let layout = DaemonLayout {
            root: t.path().to_path_buf(),
            etc: t.path().join("etc"),
        };
        let d = dir(t.path());
        fs::create_dir_all(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o750)).unwrap();
        fold_at_start(&layout);
        assert_eq!(mode(&d), DIR_MODE);

        struct Counting(AtomicUsize);
        impl Folder for Counting {
            fn fold(&self, _: &Found, _: &Ops<'_>) -> Result<Settled, ServiceError> {
                self.0.fetch_add(1, SeqCst);
                Ok(Settled::NONE)
            }
        }
        let counting: Arc<dyn Folder> = Arc::new(Counting(AtomicUsize::new(0)));
        let previous = register(Arc::clone(&counting));
        let now = registered().expect("registered");
        assert!(Arc::ptr_eq(&now, &counting));
        assert!(now.wants(&J2File::ALL), "the default takes whatever stands");
        // put back what was there, so no other test's start sees this folder
        match previous {
            Some(p) => {
                register(p);
            }
            None => {
                FOLDER.lock().unwrap_or_else(PoisonError::into_inner).take();
            }
        }
    }
}
