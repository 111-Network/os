//! Layer 8 row D25 (`os/8-storage/README.md` §5.5; §5.1 `state/datasets.json`; §22 C1): the holdings
//! index, one record per held (publisher, `id`, `version`).
//!
//! **The file**: JSON `{"schema": 1, "holdings": {"<publisher hex>:<id>@<version>": {…}}}`, mode 0600,
//! written atomically and **only on a state change**: nothing here takes a job's progress, which lives
//! in its `.blocks`. A record repeats of its catalogue entry what a holding needs once the publisher
//! drops the entry: its kind, its length, its readers, and what a pull proves it by
//! ([`Holding::to_pull`]; §7.9, §9.2, §16.2). An unknown key, at the top or in a record, and a record
//! this release cannot read are kept as their bytes and passed over, and no call writes over such a
//! record or removes it, so a rollback to an older release drops nothing (§22 C1). A file that is not
//! a small regular one, not JSON or not a `"schema": 1` object is moved aside to
//! `datasets.json.invalid-<n>` (the `state/relay.json` rule; a link is moved itself, never followed),
//! and while one lies there the index does not say which files in `blob/` may go
//! ([`HoldingsIndex::names`]). One that cannot be read may be a good one: nothing is moved, written or
//! concluded, and it is tried again after [`RETRY_AFTER`].
//!
//! **One writer** (§7.6): the daemon keeps the one [`HoldingsIndex`] of its lifetime, read once and
//! held in memory; a dataset verb opens its own under `node/lock`.
//!
//! **Files outside the tree** ([`Place::InPlace`]) are hashed once and the result kept against their
//! [`Tuple`]. [`HoldingsIndex::check_tuple`] compares it with the metadata a reader has already read
//! (the Range arm's of its open file, on every request; kiwix's one `stat`, before a start and a
//! rebuild): another tuple makes the record `unverified`, a path that is gone `disk_absent`, and
//! neither is served. What comes back is not trusted for its tuple: it is hashed again.
//! [`HoldingsIndex::rehash_due`] is that queue and [`HoldingsIndex::rehash`] its work, both the
//! `111d-dataset` thread's (§7.4): a match is `present` again; other bytes stay `unverified` against
//! the tuple they had and are not read again until it changes.
//!
//! **A start** ([`HoldingsIndex::start`]): unless the fabric store opened with its clean record, every
//! file outside the tree is `unverified`.
//!
//! **The crash order.** A pull's `partial` record is [`put`](HoldingsIndex::put) before its first byte,
//! and [`HoldingsIndex::landed`] makes it `present` once the tree holds both files. A crash between the
//! two leaves a `partial` record whose `blob/<sha256>` exists. The name alone proves nothing for the
//! entry, which may name a blob the tree holds for something else (a release's payload), so the
//! record is `present` once a pull with no source has proven the held file
//! ([`HoldingsIndex::settle_due`]).
//!
//! **A write that fails.** [`HoldingsIndex::put`] and [`HoldingsIndex::remove`] refuse, and nothing
//! changed. What was found out rather than asked for (a tuple, a hash, a start, a file landed) holds
//! in memory at once, and its write is owed: tried again at the next change and by every
//! [`HoldingsIndex::rehash_due`].
//!
//! **Never adds** (§1 rule 2): a write per block, a timer, a thread, a hash per request, a file before
//! the first holding. Every call may block on the file: a route calls it off the async runtime.

use super::catalogue::{is_id, is_version, Entry, Kind, UsedBy};
use super::pull;
use super::sidecar::{hash_file, Blocks, SidecarError};
use crate::daemon::fabric::json::{hex, parse_node_id};
use crate::daemon::origin::{dir as origin_dir, is_sha256_hex, BLOB_DIR};
use crate::util::fs::{atomic_write, read_regular};
use id111::keyset::NodeId;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// File name inside the daemon's `state/` directory (§5.1).
pub const DATASETS_FILE: &str = "datasets.json";
/// An index moved aside, before its number.
const INVALID: &str = "datasets.json.invalid-";
/// File schema. A later release that only adds keys keeps it.
pub const SCHEMA: u64 = 1;
/// Largest file read back, checked before it is read, and written: some 1,600 holdings.
pub const MAX_FILE: u64 = crate::util::fs::SMALL_FILE_MAX;
/// Longest path of a file outside the tree (`PATH_MAX`, its NUL included).
const MAX_PATH: usize = 4096;
/// Attempts at a free `datasets.json.invalid-<n>` name.
const MOVE_ASIDE_TRIES: u32 = 1000;
/// How long a file that could not be read, or moved aside, is left alone: until then every call, the
/// one of each request among them, gets the same error and costs no read of it.
const RETRY_AFTER: Duration = Duration::from_secs(10);

/// Why the index refused, or could not do, what was asked. Log-safe: no value of the file.
#[derive(Debug)]
pub enum IndexError {
    /// The file could not be read.
    Read(String),
    /// The file is invalid and could not be moved aside.
    NotMovedAside(String),
    /// A record this node never writes: the field that is wrong.
    Record(&'static str),
    /// Another file is held under this publisher, `id` and `version`; it is removed first.
    Held,
    /// A record this release cannot read is kept under this publisher, `id` and `version` (§22 C1).
    Unread,
    /// An invalid index was moved aside to this name, so what `blob/` holds for it is not known.
    SetAside(String),
    /// No record of this publisher, `id` and `version`.
    NotHeld,
    /// The index would pass [`MAX_FILE`], which the next start would refuse.
    TooLarge,
    /// The write failed.
    Write(String),
    /// The re-hash ended without a result.
    Pass(SidecarError),
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IndexError::Read(e) => write!(f, "cannot read {DATASETS_FILE}: {e}"),
            IndexError::NotMovedAside(why) => write!(f, "{DATASETS_FILE} is invalid ({why})"),
            IndexError::Record(field) => write!(f, "a holding with a wrong {field}"),
            IndexError::Held => f.write_str("a file is held under this name; remove it first"),
            IndexError::Unread => {
                f.write_str("another release's record is kept under this name and is not touched")
            }
            IndexError::SetAside(name) => write!(
                f,
                "which dataset files are held is not known while {name} is there; none is deleted"
            ),
            IndexError::NotHeld => f.write_str("no such dataset is held"),
            IndexError::TooLarge => write!(f, "{DATASETS_FILE} would pass {MAX_FILE} bytes"),
            IndexError::Write(e) => write!(f, "cannot write {DATASETS_FILE}: {e}"),
            IndexError::Pass(e) => write!(f, "hashing the file again: {e}"),
        }
    }
}

// No `source`: the text carries the cause, and `111` prints the whole chain.
impl std::error::Error for IndexError {}

impl IndexError {
    /// Why the file could not be read, once more.
    fn again(&self) -> IndexError {
        match self {
            IndexError::NotMovedAside(why) => IndexError::NotMovedAside(why.clone()),
            IndexError::Read(why) => IndexError::Read(why.clone()),
            other => IndexError::Read(other.to_string()), // none that a read gives
        }
    }
}

// ---------------------------------------------------------------- a holding

/// What a holding is held under (§5.5): two publishers, and two versions, never meet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub publisher: NodeId,
    pub id: String,
    pub version: String,
}

impl Key {
    pub fn of(publisher: NodeId, entry: &Entry) -> Key {
        Key {
            publisher,
            id: entry.id.clone(),
            version: entry.version.clone(),
        }
    }

    /// The name of a record; `:` and `@` are in no id and no version (§5.3).
    fn parse(name: &str) -> Option<Key> {
        let (publisher, rest) = name.split_once(':')?;
        let (id, version) = rest.split_once('@')?;
        (is_id(id) && is_version(version)).then_some(Key {
            publisher: parse_node_id(publisher)?,
            id: id.to_owned(),
            version: version.to_owned(),
        })
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}@{}", hex(&self.publisher), self.id, self.version)
    }
}

/// The state of a held file: the one enum of §16.2, whose `not_held` is that of an entry with no
/// record here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// A pull is on its way, or paused.
    Partial,
    /// Its bytes are its sha256: the one state that is served.
    Present,
    /// Outside the tree, and not known to be its sha256 now.
    Unverified,
    /// Outside the tree, and its path is gone.
    DiskAbsent,
}

/// What tells a file outside the tree from another, or from itself rewritten (§5.5). Compared for
/// equality only. A disk that comes back under another device number, and a filesystem that numbers its
/// inodes as it meets them (FAT, exFAT), give an untouched file another tuple: it is hashed again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tuple {
    pub dev: u64,
    pub ino: u64,
    /// The mtime, in whole seconds and the nanoseconds after them.
    pub mtime_s: i64,
    pub mtime_ns: i64,
    pub size: u64,
}

impl Tuple {
    pub fn of(meta: &Metadata) -> Tuple {
        Tuple {
            dev: meta.dev(),
            ino: meta.ino(),
            mtime_s: meta.mtime(),
            mtime_ns: meta.mtime_nsec(),
            size: meta.len(),
        }
    }
}

/// Where the bytes are (§16.2 `location`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "location", rename_all = "snake_case")]
pub enum Place {
    /// `state/origin/blob/<sha256>`, proven before its rename (§5.1 (3)).
    Origin,
    /// A file of the operator's, on an attached disk (§7.6). `tuple`: what the result of the last
    /// hash, the state, speaks for; `None` while a hash is owed.
    InPlace { path: PathBuf, tuple: Option<Tuple> },
}

/// One record: [`Entry`]'s fields that outlive the entry, then §5.5's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holding {
    pub kind: Kind,
    pub sha256: String,
    pub blake3: String,
    pub ob_log: u8,
    pub outboard_sha256: String,
    pub bytes: u64,
    pub used_by: Vec<UsedBy>,
    pub state: State,
    #[serde(flatten)]
    pub place: Place,
    /// The hash of the consent that fetched it; `None` for a file a person brought.
    pub consent: Option<String>,
    /// The job that is fetching it.
    pub job: Option<String>,
}

/// [`Holding`]'s keys: any other in a record is a later release's.
const FIELDS: [&str; 13] = [
    "kind",
    "sha256",
    "blake3",
    "ob_log",
    "outboard_sha256",
    "bytes",
    "used_by",
    "state",
    "location",
    "path",
    "tuple",
    "consent",
    "job",
];

impl Holding {
    /// The record of `entry`'s file, with no consent and no job.
    pub fn of(entry: &Entry, state: State, place: Place) -> Holding {
        Holding {
            kind: entry.kind,
            sha256: entry.sha256.clone(),
            blake3: entry.blake3.clone(),
            ob_log: entry.ob_log,
            outboard_sha256: entry.outboard_sha256.clone(),
            bytes: entry.size,
            used_by: entry.used_by.clone(),
            state,
            place,
            consent: None,
            job: None,
        }
    }

    /// What a pull of this file takes, whatever became of its catalogue entry.
    pub fn to_pull(&self) -> Result<pull::Entry, IndexError> {
        Ok(pull::Entry {
            size: self.bytes,
            sha256: self.sha256.clone(),
            blake3: (blake3::Hash::from_hex(&self.blake3))
                .map_err(|_| IndexError::Record("blake3"))?,
            ob_log: self.ob_log,
            outboard_sha256: self.outboard_sha256.clone(),
        })
    }

    /// `Err` names the first field no record of this release holds.
    fn check(&self) -> Result<(), &'static str> {
        let hash = |h: &Option<String>| h.as_deref().is_none_or(is_sha256_hex);
        let state = match (&self.place, self.state) {
            (Place::Origin, s) => matches!(s, State::Partial | State::Present),
            (Place::InPlace { tuple, .. }, State::Present) => tuple.is_some(),
            (Place::InPlace { .. }, s) => s != State::Partial,
        };
        let checks = [
            ("sha256", is_sha256_hex(&self.sha256)),
            ("blake3", is_sha256_hex(&self.blake3)),
            ("outboard_sha256", is_sha256_hex(&self.outboard_sha256)),
            ("bytes", Blocks::new(self.bytes, self.ob_log).is_ok()),
            ("state", state),
            (
                "path",
                match &self.place {
                    Place::Origin => true,
                    Place::InPlace { path, .. } => is_plain_path(path),
                },
            ),
            ("consent", hash(&self.consent)),
            ("job", self.job.as_deref().is_none_or(is_job_id)),
        ];
        match checks.iter().find(|(_, ok)| !ok) {
            Some((field, _)) => Err(field),
            None => Ok(()),
        }
    }

    /// May `new` take this record's place? A file in the tree is never lost track of, and a pull never
    /// takes the place of a held file.
    fn gives_way_to(&self, new: &Holding) -> bool {
        self.state == State::Partial
            || new.state != State::Partial
                && self.sha256 == new.sha256
                && (self.place != Place::Origin || new.place == Place::Origin)
    }

    /// Hold `path`'s file to what `found` says of it; whether the record changed.
    fn look(&mut self, found: Result<&Metadata, &io::Error>) -> bool {
        let Place::InPlace { tuple, .. } = &mut self.place else {
            return false;
        };
        let state = match found {
            Ok(meta) if tuple.is_some_and(|t| t == Tuple::of(meta)) => return false,
            Ok(_) => State::Unverified,
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => State::Unverified,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                State::DiskAbsent
            }
            // no descriptor left, an I/O error, no right to read it: nothing is known of the file
            Err(_) => return false,
        };
        let changed = self.state != state || tuple.is_some();
        (self.state, *tuple) = (state, None);
        changed
    }

    /// Outside the tree, and to be hashed.
    fn owes_hash(&self) -> bool {
        self.state == State::Unverified && matches!(self.place, Place::InPlace { tuple: None, .. })
    }
}

/// Absolute, UTF-8 (the index is JSON) and without `.`, `..` or a NUL.
fn is_plain_path(path: &Path) -> bool {
    let plain = |c| matches!(c, Component::RootDir | Component::Normal(_));
    path.is_absolute()
        && path.components().all(plain)
        && (path.to_str()).is_some_and(|p| p.len() < MAX_PATH && !p.contains('\0'))
}

/// `job-…` (§16.2, the contract's `JobId`).
fn is_job_id(s: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    (s.strip_prefix("job-")).is_some_and(|n| (1..=124).contains(&n.len()) && n.bytes().all(plain))
}

/// Open a file outside the tree to read it: no link is followed at its name, and a FIFO is not waited
/// for. The metadata to check is that of the open file.
pub fn open_in_place(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
}

// ---------------------------------------------------------------- the file

type Raw = BTreeMap<String, Box<RawValue>>;

/// One entry of `holdings`.
#[derive(Clone, Serialize)]
#[serde(untagged)]
enum Stored {
    Read(Box<Record>),
    /// A later release's, or no record at all: kept as its bytes, passed over.
    Unread(Box<RawValue>),
}

impl Stored {
    /// The names in `blob/` it gives. Of a record this release cannot read, every string that could
    /// be one: which keys it has is not known.
    fn names(&self) -> Vec<String> {
        match self {
            Stored::Read(r) => vec![r.holding.sha256.clone(), r.holding.outboard_sha256.clone()],
            Stored::Unread(raw) => {
                let strings = raw.get().split('"').filter(|s| is_sha256_hex(s));
                strings.map(str::to_owned).collect()
            }
        }
    }
}

#[derive(Clone, Serialize)]
struct Record {
    #[serde(skip)]
    key: Key,
    #[serde(flatten)]
    holding: Holding,
    /// The keys this release does not know.
    #[serde(flatten)]
    more: Raw,
}

/// The file's contents.
#[derive(Clone, Serialize)]
struct Index {
    schema: u64,
    #[serde(flatten)]
    more: Raw,
    holdings: BTreeMap<String, Stored>,
}

impl Index {
    fn empty() -> Index {
        Index {
            schema: SCHEMA,
            more: Raw::new(),
            holdings: BTreeMap::new(),
        }
    }

    /// The error is log-safe: a category and a position, never a value.
    fn decode(bytes: &[u8]) -> Result<Index, String> {
        let no_object = |e: serde_json::Error| match e.is_data() {
            true => "not a JSON object of objects".to_string(),
            false => format!("not JSON at line {} column {}", e.line(), e.column()),
        };
        let mut more: Raw = serde_json::from_slice(bytes).map_err(no_object)?;
        let schema = more.remove("schema");
        if schema.and_then(|v| serde_json::from_str(v.get()).ok()) != Some(SCHEMA) {
            return Err(format!("schema is not {SCHEMA}"));
        }
        let holdings: Raw = match more.remove("holdings") {
            Some(v) => serde_json::from_str(v.get()).map_err(no_object)?,
            None => Raw::new(),
        };
        let read = |(name, raw): (String, Box<RawValue>)| {
            let stored = match Record::read(&name, raw.get()) {
                Some(record) => Stored::Read(Box::new(record)),
                None => Stored::Unread(raw),
            };
            (name, stored)
        };
        Ok(Index {
            schema: SCHEMA,
            more,
            holdings: holdings.into_iter().map(read).collect(),
        })
    }

    fn records(&self) -> impl Iterator<Item = &Record> {
        self.holdings.values().filter_map(|s| match s {
            Stored::Read(r) => Some(&**r),
            Stored::Unread(_) => None,
        })
    }

    fn holdings_mut(&mut self) -> impl Iterator<Item = &mut Holding> {
        self.holdings.values_mut().filter_map(|s| match s {
            Stored::Read(r) => Some(&mut r.holding),
            Stored::Unread(_) => None,
        })
    }

    fn get_mut(&mut self, key: &Key) -> Option<&mut Holding> {
        match self.holdings.get_mut(&key.to_string()) {
            Some(Stored::Read(r)) => Some(&mut r.holding),
            _ => None,
        }
    }

    /// Whether the record changed.
    fn put(&mut self, key: Key, holding: Holding) -> Result<bool, IndexError> {
        holding.check().map_err(IndexError::Record)?;
        let name = key.to_string();
        if Key::parse(&name).as_ref() != Some(&key) {
            return Err(IndexError::Record("id or version"));
        }
        match self.holdings.get_mut(&name) {
            Some(Stored::Read(old)) if old.holding == holding => return Ok(false),
            Some(Stored::Read(old)) if !old.holding.gives_way_to(&holding) => {
                return Err(IndexError::Held)
            }
            Some(Stored::Read(old)) => old.holding = holding,
            Some(Stored::Unread(_)) => return Err(IndexError::Unread),
            None => {
                let more = Raw::new();
                let record = Record { key, holding, more };
                self.holdings.insert(name, Stored::Read(Box::new(record)));
            }
        }
        Ok(true)
    }

    /// Whether there was one.
    fn remove(&mut self, key: &Key) -> Result<bool, IndexError> {
        let name = key.to_string();
        if let Some(Stored::Unread(_)) = self.holdings.get(&name) {
            return Err(IndexError::Unread);
        }
        Ok(self.holdings.remove(&name).is_some())
    }
}

impl Record {
    fn read(name: &str, raw: &str) -> Option<Record> {
        let mut more: Raw = serde_json::from_str(raw).ok()?;
        // alone: a key this release does not know may hold what serde_json cannot (`1e999`)
        let known: Raw = (FIELDS.iter().filter_map(|f| more.remove_entry(*f))).collect();
        let known = serde_json::to_string(&known).ok()?;
        let holding: Holding = serde_json::from_str(&known).ok()?;
        holding.check().ok()?;
        Some(Record {
            key: Key::parse(name)?,
            holding,
            more,
        })
    }
}

// ---------------------------------------------------------------- the index

/// §5.5 "The unclean signal": how the fabric store (`mesh111::store`) opened at this start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FabricStart {
    /// With the clean record of the last shutdown.
    Clean,
    /// Without it: a crash, or a power cut.
    Unclean,
    /// Not at all (a newer `user_version`, a damaged file; §13.7), so nobody can say.
    NotOpened,
}

/// `state/datasets.json` and what is known since (module doc).
pub struct HoldingsIndex {
    state_dir: PathBuf,
    inner: Mutex<Inner>,
}

struct Inner {
    /// The start whose rules the first good read applies; `None` for a verb.
    start: Option<FabricStart>,
    /// `None` until the file could be read.
    open: Option<Open>,
    /// Why it last could not be, and when that was: said on stderr once, not at every call.
    failed: Option<(Instant, IndexError)>,
}

struct Open {
    index: Index,
    /// The file may not hold [`Self::index`]: a write failed.
    owed: bool,
    /// Files whose re-hash could not read them, by the tuple they had, `None` for one that did not
    /// open: not due again in this run while that stands.
    unreadable: BTreeMap<String, Option<Tuple>>,
    /// Why the last write failed, as said on stderr: once, not at every call.
    said: Option<String>,
}

impl HoldingsIndex {
    /// The daemon's, at its start: the file read and the start's rules applied. A file that cannot be
    /// read now is read, and the rules are applied, at a later call ([`RETRY_AFTER`]).
    pub fn start(state_dir: &Path, fabric: FabricStart) -> HoldingsIndex {
        let index = HoldingsIndex::new(state_dir, Some(fabric));
        let _ = index.with(|_| ()); // said on stderr
        index
    }

    /// A dataset verb's, under `node/lock` with the daemon stopped (§7.6).
    pub fn open(state_dir: &Path) -> HoldingsIndex {
        HoldingsIndex::new(state_dir, None)
    }

    fn new(state_dir: &Path, start: Option<FabricStart>) -> HoldingsIndex {
        HoldingsIndex {
            state_dir: state_dir.to_owned(),
            inner: Mutex::new(Inner {
                start,
                open: None,
                failed: None,
            }),
        }
    }

    // ---- what is held

    /// Every holding, by publisher, id and version.
    pub fn list(&self) -> Result<Vec<(Key, Holding)>, IndexError> {
        self.filtered(|_| true)
    }

    /// The holdings of the file `sha256`: two publishers may list one file.
    pub fn of_sha256(&self, sha256: &str) -> Result<Vec<(Key, Holding)>, IndexError> {
        self.filtered(|r| r.holding.sha256 == sha256)
    }

    /// Every name in `blob/` a record gives, files' and sidecars', those of the records this release
    /// cannot read among them: what a deletion there leaves alone (§7.9). On an error nothing may be
    /// deleted there for want of a record. An index that was moved aside named files this one does
    /// not, over a restart too: [`IndexError::SetAside`] until a person takes that file away.
    /// For a deletion, not for a request: it lists `state/`.
    pub fn names(&self) -> Result<BTreeSet<String>, IndexError> {
        self.with(|open| match set_aside(&self.state_dir) {
            Ok(None) => Ok((open.index.holdings.values())
                .flat_map(Stored::names)
                .collect()),
            Ok(Some(name)) => Err(IndexError::SetAside(name)),
            Err(e) => Err(IndexError::Read(e.to_string())),
        })?
    }

    pub fn get(&self, key: &Key) -> Result<Option<Holding>, IndexError> {
        self.with(|open| open.index.get_mut(key).cloned())
    }

    fn filtered(&self, keep: impl Fn(&Record) -> bool) -> Result<Vec<(Key, Holding)>, IndexError> {
        let pair = |r: &Record| (r.key.clone(), r.holding.clone());
        self.with(|open| {
            let kept = open.index.records().filter(|r| keep(r));
            kept.map(pair).collect()
        })
    }

    // ---- what is asked for

    /// Record these holdings, all or none, in one write; `false`: they were recorded as they are.
    /// A pull's `partial` record is put before its first byte. [`IndexError::Held`]: the record of a
    /// held file gives way only to one of the same file, never to a pull's. [`IndexError::Unread`]:
    /// one this release cannot read gives way to none.
    pub fn put(
        &self,
        holdings: impl IntoIterator<Item = (Key, Holding)>,
    ) -> Result<bool, IndexError> {
        self.change(|index| {
            let mut changed = false;
            for (key, holding) in holdings {
                changed |= index.put(key, holding)?;
            }
            Ok(changed)
        })
    }

    /// Forget a holding; its files are the caller's (§7.9). `false`: there was none. A record this
    /// release cannot read stays: [`IndexError::Unread`].
    pub fn remove(&self, key: &Key) -> Result<bool, IndexError> {
        self.change(|index| index.remove(key))
    }

    // ---- what is found out

    /// The pulls a stop cut off after their rename: `partial` records whose `blob/<sha256>` is there.
    /// Asked once, at a start, before any job runs. The `111d-dataset` thread proves each with a
    /// [`pull::Pull`] of [`Holding::to_pull`] and no source, [`HoldingsIndex::landed`] its closure.
    pub fn settle_due(&self) -> Result<Vec<(Key, Holding)>, IndexError> {
        let blobs = origin_dir(&self.state_dir).join(BLOB_DIR);
        let there = |sha256: &str| {
            let found = std::fs::symlink_metadata(blobs.join(sha256));
            found.is_ok_and(|m| m.is_file())
        };
        self.filtered(|r| r.holding.state == State::Partial && there(&r.holding.sha256))
    }

    /// What a pull of the file `sha256` calls once the tree holds it and its sidecar: the record is
    /// `present`, and its job over. One that is gone or names another file by now is left as it is,
    /// and that is an error.
    pub fn landed(&self, key: &Key, sha256: &str) -> io::Result<()> {
        let told = self.with(|open| {
            let held = open.index.get_mut(key).filter(|h| h.sha256 == sha256);
            let held = held.ok_or(IndexError::NotHeld)?;
            let now = Holding {
                state: State::Present,
                place: Place::Origin,
                job: None,
                ..held.clone()
            };
            if *held != now {
                *held = now;
                self.save(open);
            }
            Ok(())
        });
        told.and_then(|told| told).map_err(io::Error::other)
    }

    /// The out-of-tree rule (§5.5): may this holding's file be read now? `found` is the metadata the
    /// caller read of it, or the error it got: the Range arm's of the file it opened
    /// ([`open_in_place`]), kiwix's of the path (`symlink_metadata`). A change is recorded once, and
    /// the file is due for a hash. A file in the tree was proven before its rename and has no tuple.
    pub fn check_tuple(&self, key: &Key, found: Result<&Metadata, &io::Error>) -> bool {
        let served = self.with(|open| {
            let Some(holding) = open.index.get_mut(key) else {
                return false;
            };
            let changed = holding.look(found);
            let served = holding.state == State::Present && found.is_ok();
            let name = key.to_string();
            let anew = found.is_ok_and(|m| open.unreadable.get(&name) != Some(&Some(Tuple::of(m))));
            if changed || anew {
                open.unreadable.remove(&name);
            }
            if changed {
                self.save(open);
            }
            served
        });
        served.unwrap_or(false) // no index, nothing known: said on stderr
    }

    /// The files outside the tree that wait for a hash (§7.4: one after another on the `111d-dataset`
    /// thread). In memory, but for a write that is owed: it is tried first.
    pub fn rehash_due(&self) -> Vec<Key> {
        let due = self.with(|open| {
            if open.owed {
                self.save(open);
            }
            let due = (open.index.records()).filter(|r| {
                r.holding.owes_hash() && !open.unreadable.contains_key(&r.key.to_string())
            });
            due.map(|r| r.key.clone()).collect()
        });
        due.unwrap_or_default()
    }

    /// Hash one of them, in one read: `present` again when it is its sha256. `each` sees every run of
    /// bytes, and `false` ends the pass, which leaves the file due; so does a file written meanwhile.
    /// One that cannot be read is due again once [`HoldingsIndex::check_tuple`] is shown another file
    /// there, or one that opens where none did.
    pub fn rehash(&self, key: &Key, each: impl FnMut(&[u8]) -> bool) -> Result<State, IndexError> {
        let held = self.get(key)?.ok_or(IndexError::NotHeld)?;
        let Place::InPlace { path, .. } = &held.place else {
            return Ok(held.state);
        };
        let mut opened = None;
        let result = hash_in_place(path, &held, &mut opened, each);
        if let Err(SidecarError::Read(e)) = &result {
            self.check_tuple(key, Err(e));
        }
        self.with(|open| {
            let holding = open.index.get_mut(key).ok_or(IndexError::NotHeld)?;
            // else it was removed, put anew or unplugged meanwhile, and that stands
            let same = holding.owes_hash() && holding.sha256 == held.sha256;
            match (&mut holding.place, result) {
                (Place::InPlace { path: now, tuple }, Ok((is_it, of))) if same && now == path => {
                    *tuple = Some(of);
                    if is_it {
                        holding.state = State::Present;
                    }
                    let state = holding.state;
                    self.save(open);
                    Ok(state)
                }
                (_, Ok(_)) => Ok(holding.state),
                (_, Err(e)) => {
                    if same && matches!(e, SidecarError::Read(_)) {
                        open.unreadable.insert(key.to_string(), opened);
                    }
                    Err(IndexError::Pass(e))
                }
            }
        })?
    }

    // ---- the file

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `f` on the index, read first if it was not yet.
    fn with<R>(&self, f: impl FnOnce(&mut Open) -> R) -> Result<R, IndexError> {
        let mut inner = self.lock();
        let Inner {
            start,
            open,
            failed,
        } = &mut *inner;
        let open = match open {
            Some(open) => open,
            none => {
                if let Some((at, e)) = failed {
                    if at.elapsed() < RETRY_AFTER {
                        return Err(e.again());
                    }
                }
                match self.load(*start) {
                    Ok(read) => {
                        *failed = None;
                        none.insert(read)
                    }
                    Err(e) => {
                        let mut said = failed.take().map(|(_, e)| line(&e));
                        say_once(&mut said, &e);
                        *failed = Some((Instant::now(), e.again()));
                        return Err(e);
                    }
                }
            }
        };
        Ok(f(open))
    }

    fn load(&self, start: Option<FabricStart>) -> Result<Open, IndexError> {
        let mut open = Open {
            index: read_index(&self.state_dir)?,
            owed: false,
            unreadable: BTreeMap::new(),
            said: None,
        };
        let Some(fabric) = start else {
            return Ok(open);
        };
        if fabric == FabricStart::Clean {
            return Ok(open);
        }
        let mut changed = false;
        for holding in open.index.holdings_mut() {
            if let Place::InPlace { tuple, .. } = &mut holding.place {
                changed |= holding.state != State::Unverified || tuple.is_some();
                (holding.state, *tuple) = (State::Unverified, None);
            }
        }
        if changed {
            self.save(&mut open);
        }
        Ok(open)
    }

    /// What is asked for: on disk first, or refused with nothing changed.
    fn change(
        &self,
        f: impl FnOnce(&mut Index) -> Result<bool, IndexError>,
    ) -> Result<bool, IndexError> {
        self.with(|open| {
            let mut after = open.index.clone();
            let changed = f(&mut after)?;
            if changed || open.owed {
                if let Err(e) = self.write(&after) {
                    // it may still have reached the disk, which is owed the index that holds
                    open.owed |= matches!(e, IndexError::Write(_));
                    return Err(e);
                }
                (open.owed, open.said) = (false, None);
            }
            open.index = after;
            Ok(changed)
        })?
    }

    /// What was found out: it holds in memory, and is owed to the disk until a write succeeds.
    fn save(&self, open: &mut Open) {
        match self.write(&open.index) {
            Ok(()) => (open.owed, open.said) = (false, None),
            Err(e) => {
                open.owed = true;
                say_once(&mut open.said, &e);
            }
        }
    }

    fn write(&self, index: &Index) -> Result<(), IndexError> {
        let mut bytes = serde_json::to_vec(index).map_err(|e| IndexError::Write(e.to_string()))?;
        bytes.push(b'\n');
        if bytes.len() as u64 > MAX_FILE {
            return Err(IndexError::TooLarge);
        }
        atomic_write(&self.state_dir.join(DATASETS_FILE), &bytes, 0o600)
            .map_err(|e| IndexError::Write(format!("{e:#}")))
    }
}

/// Whether `path`'s file is `held`'s, and the tuple that speaks for. One of another length is not, and
/// is not read. `opened` is told the tuple of the file that was open.
fn hash_in_place(
    path: &Path,
    held: &Holding,
    opened: &mut Option<Tuple>,
    each: impl FnMut(&[u8]) -> bool,
) -> Result<(bool, Tuple), SidecarError> {
    let file = open_in_place(path).map_err(SidecarError::Read)?;
    let found = file.metadata().map_err(SidecarError::Read)?;
    *opened = Some(Tuple::of(&found));
    if !found.is_file() || found.len() != held.bytes {
        return Ok((false, Tuple::of(&found)));
    }
    let blocks = Blocks::new(held.bytes, held.ob_log)?;
    let (hashes, of) = hash_file(&file, blocks, io::sink(), each)?;
    Ok((hashes.sha256 == held.sha256, Tuple::of(&of)))
}

/// The name of an index [`read_index`] moved aside, at this start or an earlier one, that is still
/// there.
fn set_aside(state_dir: &Path) -> io::Result<Option<String>> {
    for entry in std::fs::read_dir(state_dir)? {
        let name = entry?.file_name();
        if let Some(name) = name.to_str().filter(|n| n.starts_with(INVALID)) {
            return Ok(Some(name.to_owned()));
        }
    }
    Ok(None)
}

/// The file's index: empty when there is none, or when it was invalid and is moved aside.
fn read_index(state_dir: &Path) -> Result<Index, IndexError> {
    let path = state_dir.join(DATASETS_FILE);
    let read = match read_regular(&path, MAX_FILE) {
        Ok((bytes, _)) => Index::decode(&bytes),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Index::empty()),
        // a link or a socket is no regular file either; else nothing is known of it
        Err(e)
            if e.kind() == ErrorKind::InvalidData
                || matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENXIO)) =>
        {
            Err("not a small regular file".to_string())
        }
        Err(e) => return Err(IndexError::Read(e.to_string())),
    };
    let why = match read {
        Ok(index) => return Ok(index),
        Err(why) => why,
    };
    let to = (1..=MOVE_ASIDE_TRIES)
        .map(|n| state_dir.join(format!("{INVALID}{n}")))
        .find(|to| std::fs::symlink_metadata(to).is_err())
        .ok_or_else(|| IndexError::NotMovedAside(format!("{why}; no free name beside it")))?;
    std::fs::rename(&path, &to)
        .map_err(|e| IndexError::NotMovedAside(format!("{why}; cannot move it aside: {e}")))?;
    eprintln!(
        "111 datasets: {} invalid ({why}); moved to {}; nothing is held, and no dataset file is \
         deleted while it is there",
        path.display(),
        to.display()
    );
    Ok(Index::empty())
}

fn line(e: &IndexError) -> String {
    format!("111 datasets: {e}")
}

/// One line on stderr, unless it was the last one said.
fn say_once(said: &mut Option<String>, e: &IndexError) {
    let line = line(e);
    if said.as_ref() != Some(&line) {
        eprintln!("{line}");
        *said = Some(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::datasets::pull::{Pull, PullError, INCOMING_DIR};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::slice::from_ref;
    use std::time::SystemTime;

    fn sha256(bytes: &[u8]) -> String {
        id111::encoding::hex_encode(&Sha256::digest(bytes).into())
    }

    /// What a catalogue lists for `bytes`, one block at most: its sidecar is empty.
    fn entry(id: &str, version: &str, bytes: &[u8]) -> Entry {
        Entry {
            id: id.into(),
            kind: Kind::Zim,
            name: "North".into(),
            version: version.into(),
            seq: 1,
            size: bytes.len() as u64,
            sha256: sha256(bytes),
            blake3: blake3::hash(bytes).to_string(),
            ob_log: 12,
            outboard_sha256: sha256(b""),
            licence: "CC0-1.0".into(),
            attribution: String::new(),
            source_url: "https://example.org/north.zim".into(),
            built: String::new(),
            requires: None,
            fits: None,
            used_by: vec![UsedBy::Encyclopedia, UsedBy::Agent],
            book: None,
        }
    }

    fn key(publisher: u8, id: &str, version: &str) -> Key {
        Key {
            publisher: NodeId::from([publisher; 32]),
            id: id.into(),
            version: version.into(),
        }
    }

    /// A pull of `bytes` on its way, under publisher 7.
    fn pull(id: &str, bytes: &[u8]) -> (Key, Holding) {
        let entry = entry(id, "1", bytes);
        let holding = Holding {
            consent: Some("c".repeat(64)),
            job: Some("job-1".into()),
            ..Holding::of(&entry, State::Partial, Place::Origin)
        };
        (Key::of(NodeId::from([7; 32]), &entry), holding)
    }

    /// A node's `state/`, and an operator's disk beside it.
    struct Node(tempfile::TempDir);

    impl Node {
        fn new() -> Node {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("state")).unwrap();
            std::fs::create_dir(dir.path().join("disk")).unwrap();
            Node(dir)
        }

        fn state(&self) -> PathBuf {
            self.0.path().join("state")
        }

        fn file(&self) -> PathBuf {
            self.state().join(DATASETS_FILE)
        }

        fn json(&self) -> Value {
            serde_json::from_slice(&std::fs::read(self.file()).unwrap()).unwrap()
        }

        /// The state on disk of `key`.
        fn stored(&self, key: &Key) -> Value {
            self.json()["holdings"][key.to_string()]["state"].clone()
        }

        /// Every write is a rename: another inode.
        fn stamp(&self) -> (u64, i64, i64) {
            let m = std::fs::metadata(self.file()).unwrap();
            (m.ino(), m.mtime(), m.mtime_nsec())
        }

        fn blob(&self, bytes: &[u8]) -> PathBuf {
            let dir = origin_dir(&self.state()).join(BLOB_DIR);
            std::fs::create_dir_all(&dir).unwrap();
            dir.join(sha256(bytes))
        }

        /// The pull of `held`'s file, with no source: what it needs is on the disk, or it ends.
        fn pull(
            &self,
            held: &Holding,
            landed: impl FnOnce() -> io::Result<()>,
        ) -> Result<(), PullError> {
            let pull = Pull {
                origin: &origin_dir(&self.state()),
                entry: &held.to_pull().unwrap(),
                sources: &[],
            };
            pull.run(|_| true, landed)
        }

        /// `bytes` on the operator's disk, hashed and registered as `id`.
        fn in_place(&self, index: &HoldingsIndex, id: &str, bytes: &[u8]) -> (Key, PathBuf) {
            let path = self.0.path().join("disk").join(id);
            std::fs::write(&path, bytes).unwrap();
            let tuple = Some(Tuple::of(&std::fs::metadata(&path).unwrap()));
            let place = Place::InPlace {
                path: path.clone(),
                tuple,
            };
            let holding = Holding::of(&entry(id, "1", bytes), State::Present, place);
            assert!(index.put([(key(7, id, "1"), holding)]).unwrap());
            (key(7, id, "1"), path)
        }
    }

    fn state(index: &HoldingsIndex, key: &Key) -> State {
        index.get(key).unwrap().unwrap().state
    }

    /// The Range arm's read of one request: the open file's metadata.
    fn asked(index: &HoldingsIndex, key: &Key, path: &Path) -> bool {
        match open_in_place(path).and_then(|f| f.metadata()) {
            Ok(meta) => index.check_tuple(key, Ok(&meta)),
            Err(e) => index.check_tuple(key, Err(&e)),
        }
    }

    /// As if the last failed read were [`RETRY_AFTER`] ago.
    fn wait_out(index: &HoldingsIndex) {
        let mut inner = index.lock();
        let (at, _) = inner.failed.as_mut().unwrap();
        *at = at.checked_sub(RETRY_AFTER).unwrap();
    }

    fn touch(path: &Path, seconds: u64) {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(at).unwrap();
    }

    #[test]
    fn an_absent_index_is_empty_and_no_file_is_made() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Unclean);
        assert!(index.list().unwrap().is_empty() && index.rehash_due().is_empty());
        assert!(!index.remove(&key(7, "north", "1")).unwrap());
        assert!(!index.put([]).unwrap());
        assert_eq!(std::fs::read_dir(node.state()).unwrap().count(), 0);
    }

    #[test]
    fn holdings_round_trip_by_publisher_id_and_version_at_0600() {
        let node = Node::new();
        let (_, holding) = pull("north", b"one");
        let tuple = Tuple {
            dev: u64::MAX,
            ino: u64::MAX,
            mtime_s: i64::MIN,
            mtime_ns: 999_999_999,
            size: 3,
        };
        let place = Place::InPlace {
            path: "/mnt/a disk/north.zim".into(),
            tuple: Some(tuple),
        };
        let all = [
            (key(7, "north", "1"), holding.clone()),
            (key(7, "north", "2"), holding.clone()),
            (
                key(8, "north", "1"),
                Holding::of(&entry("north", "1", b"one"), State::Present, place),
            ),
        ];
        let index = HoldingsIndex::open(&node.state());
        assert!(index.put(all.clone()).unwrap());
        let mode = std::fs::metadata(node.file()).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600);

        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        assert_eq!(index.list().unwrap(), all);
        assert_eq!(index.of_sha256(&sha256(b"one")).unwrap(), all);
        assert!(index.of_sha256(&sha256(b"two")).unwrap().is_empty());
        assert!(index.remove(&all[1].0).unwrap());
        assert_eq!(
            HoldingsIndex::open(&node.state()).list().unwrap(),
            [all[0].clone(), all[2].clone()]
        );

        let json = node.json();
        assert_eq!(json["schema"], 1);
        let in_place = &json["holdings"][format!("{}:north@1", "08".repeat(32))];
        assert_eq!(in_place["location"], "in_place");
        let mut keys: Vec<_> = in_place.as_object().unwrap().keys().collect();
        let mut known = FIELDS.to_vec();
        keys.sort_unstable();
        known.sort_unstable();
        assert_eq!(keys, known);
    }

    /// G15 (10): `partial` before the first byte, and a kill between the rename and the write of the
    /// index. The pull is the one a job runs (row D31).
    #[test]
    fn a_partial_record_whose_blob_exists_is_present_once_the_held_file_is_proven() {
        let node = Node::new();
        let (north, holding) = pull("north", b"north");
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        index.put([(north.clone(), holding.clone())]).unwrap();
        assert_eq!(node.stored(&north), "partial");
        assert!(index.settle_due().unwrap().is_empty(), "nothing came yet");

        let incoming = origin_dir(&node.state()).join(INCOMING_DIR);
        std::fs::create_dir_all(&incoming).unwrap();
        std::fs::write(
            incoming.join(format!("{}.part", sha256(b"north"))),
            b"north",
        )
        .unwrap();
        let killed = node.pull(&holding, || Err(io::Error::other("killed")));
        assert!(matches!(killed, Err(PullError::Index(_))));
        assert!(node.blob(b"north").is_file());

        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let due = index.settle_due().unwrap();
        assert_eq!(due, [(north.clone(), holding.clone())]);
        node.pull(&due[0].1, || index.landed(&north, &holding.sha256))
            .unwrap();
        let present = Holding {
            state: State::Present,
            job: None,
            ..holding
        };
        assert_eq!(index.get(&north).unwrap(), Some(present));
        assert_eq!(node.stored(&north), "present");
        for index in [
            index,
            HoldingsIndex::start(&node.state(), FabricStart::Clean),
        ] {
            assert!(index.settle_due().unwrap().is_empty());
            assert!(asked(&index, &north, &node.blob(b"north")));
        }
    }

    /// An entry can name a blob the tree holds for something else, and a kill can fall anywhere.
    #[test]
    fn a_blob_s_name_alone_makes_no_record_present() {
        let node = Node::new();
        let (payload, mut holding) = pull("payload", b"a release's payload");
        std::fs::write(node.blob(b"a release's payload"), b"a release's payload").unwrap();
        holding.bytes = 4_000;
        let index = HoldingsIndex::open(&node.state());
        index.put([(payload.clone(), holding.clone())]).unwrap();
        index
            .put(["away", "linked", "folder"].map(|n| pull(n, n.as_bytes())))
            .unwrap();
        symlink(node.blob(b"a release's payload"), node.blob(b"linked")).unwrap();
        std::fs::create_dir(node.blob(b"folder")).unwrap();

        let index = HoldingsIndex::start(&node.state(), FabricStart::Unclean);
        assert_eq!(state(&index, &payload), State::Partial);
        assert_eq!(
            index.settle_due().unwrap(),
            [(payload.clone(), holding.clone())]
        );
        let settled = node.pull(&holding, || index.landed(&payload, &holding.sha256));
        assert!(matches!(settled, Err(PullError::NameMismatch)));
        assert_eq!(state(&index, &payload), State::Partial);
        assert!(!asked(&index, &payload, &node.blob(b"a release's payload")));
        assert!(node.blob(b"a release's payload").is_file());
    }

    #[test]
    fn a_landed_file_is_told_to_its_own_record_only() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let (north, holding) = pull("north", b"north");
        let gone = index.landed(&north, &holding.sha256);
        assert!(gone.unwrap_err().to_string().contains("no such dataset"));
        // cancelled, and asked for anew with another file
        index.put([pull("north", b"other bytes")]).unwrap();
        let stamp = node.stamp();
        assert!(index.landed(&north, &holding.sha256).is_err());
        assert_eq!(state(&index, &north), State::Partial);
        assert_eq!(node.stamp(), stamp);

        index.put([(north.clone(), holding.clone())]).unwrap();
        // a write that fails: the file is there all the same, and the disk is owed the record
        let good = std::fs::read(node.file()).unwrap();
        std::fs::remove_file(node.file()).unwrap();
        std::fs::create_dir_all(node.file().join("x")).unwrap();
        index.landed(&north, &holding.sha256).unwrap();
        assert_eq!(state(&index, &north), State::Present);
        std::fs::remove_dir_all(node.file()).unwrap();
        std::fs::write(node.file(), good).unwrap();
        assert!(index.rehash_due().is_empty());
        assert_eq!(node.stored(&north), "present");
        // told again, nothing is written
        let stamp = node.stamp();
        index.landed(&north, &holding.sha256).unwrap();
        assert_eq!(node.stamp(), stamp);
    }

    /// §7.9: a record of another release names files this one must not delete.
    #[test]
    fn every_name_in_the_tree_is_known_those_of_an_unread_record_too() {
        let node = Node::new();
        let index = HoldingsIndex::open(&node.state());
        let (north, holding) = pull("north", b"north");
        index.put([(north.clone(), holding.clone())]).unwrap();
        let mut json = node.json();
        let (file, sidecar) = ("a".repeat(64), "b".repeat(64));
        // a key this release knows, of another type, and one it does not
        json["holdings"]["later"] =
            json!({"sha256": file, "outboard_sha256": 7, "parts": [{"of": sidecar}]});
        json["holdings"]["what"] = json!(7);
        std::fs::write(node.file(), json.to_string()).unwrap();
        let index = HoldingsIndex::open(&node.state());
        assert_eq!(index.list().unwrap().len(), 1);
        let all = [holding.sha256, holding.outboard_sha256, file, sidecar];
        assert_eq!(index.names().unwrap(), BTreeSet::from(all.clone()));
        index.remove(&north).unwrap();
        assert_eq!(
            index.names().unwrap(),
            BTreeSet::from([all[2].clone(), all[3].clone()])
        );
    }

    /// A later release's `"schema": 2`, say, and a rollback: the files it names are still in `blob/`.
    #[test]
    fn which_files_are_held_is_not_known_while_an_invalid_index_lies_aside() {
        let node = Node::new();
        std::fs::write(node.file(), r#"{"schema":2,"holdings":{}}"#).unwrap();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let aside = node.state().join("datasets.json.invalid-1");
        for index in [
            index,
            // nothing was written since: the file is absent, as on a node that holds nothing
            HoldingsIndex::start(&node.state(), FabricStart::Clean),
        ] {
            assert!(index.list().unwrap().is_empty() && aside.is_file());
            let names = index.names();
            assert!(matches!(names, Err(IndexError::SetAside(n)) if aside.ends_with(&n)));
        }
        // what is held since does not make up for it
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let (north, holding) = pull("north", b"north");
        index.put([(north, holding.clone())]).unwrap();
        assert!(matches!(index.names(), Err(IndexError::SetAside(_))));
        // a person has dealt with it, in whatever order
        std::fs::rename(&aside, node.state().join("datasets.json.invalid-3")).unwrap();
        assert!(matches!(index.names(), Err(IndexError::SetAside(_))));
        std::fs::remove_file(node.state().join("datasets.json.invalid-3")).unwrap();
        let names = BTreeSet::from([holding.sha256, holding.outboard_sha256]);
        assert_eq!(index.names().unwrap(), names);
    }

    /// G15 (8): one `stat` or `fstat` per look, and no result outlives a change.
    #[test]
    fn a_changed_tuple_is_unverified_and_a_gone_path_disk_absent() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let (north, path) = node.in_place(&index, "north", b"north");
        let (south, _) = node.in_place(&index, "south", b"south");
        touch(&path, 1_000);
        let first = std::fs::metadata(&path).unwrap();
        assert!(!asked(&index, &north, &path), "an mtime change");
        assert_eq!(state(&index, &north), State::Unverified);
        assert_eq!(node.stored(&north), "unverified");
        assert_eq!(index.rehash_due(), from_ref(&north));
        assert_eq!(state(&index, &south), State::Present);

        // unplugged, and plugged in again: what was written to it elsewhere kept its times, too
        let away = path.with_extension("away");
        std::fs::rename(&path, &away).unwrap();
        assert!(!asked(&index, &north, &path), "a gone path");
        assert_eq!(node.stored(&north), "disk_absent");
        assert!(index.rehash_due().is_empty(), "nothing to read");
        std::fs::rename(&away, &path).unwrap();
        assert_eq!(
            Tuple::of(&std::fs::metadata(&path).unwrap()),
            Tuple::of(&first)
        );
        assert!(!asked(&index, &north, &path), "back, and not hashed yet");
        assert_eq!(node.stored(&north), "unverified");
        assert_eq!(index.rehash_due(), from_ref(&north));
        // the disk's mount point is a directory without the disk
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path.parent().unwrap(), b"").unwrap();
        assert!(!asked(&index, &north, &path));
        assert_eq!(state(&index, &north), State::DiskAbsent);
    }

    #[test]
    fn a_file_swapped_under_its_name_is_not_served() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        for (id, swap) in [("other", 0), ("link", 1), ("folder", 2)] {
            let (key, path) = node.in_place(&index, id, b"north");
            assert!(asked(&index, &key, &path));
            let was = std::fs::metadata(&path).unwrap().modified().unwrap();
            let kept = path.with_extension("kept");
            std::fs::rename(&path, &kept).unwrap();
            match swap {
                // the same length and times
                0 => {
                    std::fs::write(&path, b"south").unwrap();
                    let file = OpenOptions::new().write(true).open(&path).unwrap();
                    file.set_modified(was).unwrap();
                }
                1 => symlink(&kept, &path).unwrap(),
                _ => std::fs::create_dir(&path).unwrap(),
            }
            assert!(!asked(&index, &key, &path), "{id}");
            assert_eq!(state(&index, &key), State::Unverified, "{id}");
        }
    }

    /// No descriptor left, or an I/O error: not served now, and not read again for it.
    #[test]
    fn an_error_that_says_nothing_of_the_file_concludes_nothing() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let (key, path) = node.in_place(&index, "north", b"north");
        let stamp = node.stamp();
        for errno in [libc::EMFILE, libc::EIO, libc::EACCES] {
            assert!(!index.check_tuple(&key, Err(&io::Error::from_raw_os_error(errno))));
        }
        assert_eq!(state(&index, &key), State::Present);
        assert!(asked(&index, &key, &path));
        assert_eq!(node.stamp(), stamp);
        // what is not held is not served, whatever is at its path
        let other = Key {
            version: "2".into(),
            ..key
        };
        assert!(!asked(&index, &other, &path));
    }

    /// G15 (8): after a crash, and while the fabric store cannot say whether there was one.
    #[test]
    fn after_a_start_without_a_clean_record_every_file_outside_the_tree_is_unverified() {
        for fabric in [FabricStart::Unclean, FabricStart::NotOpened] {
            let node = Node::new();
            let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
            let (north, path) = node.in_place(&index, "north", b"north");
            let (south, gone) = node.in_place(&index, "south", b"south");
            std::fs::remove_file(&gone).unwrap();
            assert!(!asked(&index, &south, &gone));
            std::fs::write(node.blob(b"tree"), b"tree").unwrap();
            let (tree, holding) = pull("tree", b"tree");
            index.put([(tree.clone(), holding.clone())]).unwrap();
            index.landed(&tree, &holding.sha256).unwrap();

            let clean = HoldingsIndex::start(&node.state(), FabricStart::Clean);
            assert!(asked(&clean, &north, &path));
            assert_eq!(state(&clean, &south), State::DiskAbsent);
            let verb = HoldingsIndex::open(&node.state());
            assert_eq!(state(&verb, &north), State::Present);

            let index = HoldingsIndex::start(&node.state(), fabric);
            assert_eq!(node.stored(&north), "unverified", "{fabric:?}");
            assert_eq!(index.rehash_due(), [north.clone(), south], "{fabric:?}");
            assert!(!asked(&index, &north, &path), "{fabric:?}");
            assert_eq!(state(&index, &tree), State::Present, "{fabric:?}");
            // written before a clean shutdown can hide the crash
            let next = HoldingsIndex::start(&node.state(), FabricStart::Clean);
            assert_eq!(state(&next, &north), State::Unverified, "{fabric:?}");
        }
    }

    #[test]
    fn a_match_is_present_again_and_other_bytes_are_read_once() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let (same, same_at) = node.in_place(&index, "same", &[1; 70_000]);
        let (other, other_at) = node.in_place(&index, "other", &[2; 70_000]);
        let (short, short_at) = node.in_place(&index, "short", &[3; 70_000]);
        std::fs::write(&other_at, [9; 70_000]).unwrap();
        std::fs::write(&short_at, [3; 60_000]).unwrap();
        touch(&same_at, 1_000);
        for (key, path) in [(&same, &same_at), (&other, &other_at), (&short, &short_at)] {
            // whatever step the filesystem keeps times in
            let was = std::fs::metadata(path).unwrap().mtime() as u64;
            touch(path, was + 10);
            assert!(!asked(&index, key, path));
        }
        assert_eq!(
            index.rehash_due(),
            [other.clone(), same.clone(), short.clone()]
        );

        // stopped (a cancel, a shutdown): still due
        let stopped = index.rehash(&same, |_| false);
        assert!(matches!(
            stopped,
            Err(IndexError::Pass(SidecarError::Stopped))
        ));
        assert_eq!(index.rehash_due().len(), 3);

        let hash = |key| {
            let mut read = 0;
            let count = |run: &[u8]| {
                read += run.len();
                true
            };
            (index.rehash(key, count).unwrap(), read)
        };
        let (same_now, other_now) = std::thread::scope(|s| {
            let a = s.spawn(|| hash(&same));
            let b = s.spawn(|| hash(&other));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(same_now, (State::Present, 70_000));
        assert_eq!(other_now, (State::Unverified, 70_000));
        assert_eq!(hash(&short), (State::Unverified, 0), "another length");
        assert_eq!(node.stored(&same), "present");
        assert!(asked(&index, &same, &same_at));

        // the result holds against the tuple, over a restart, until the tuple changes
        for index in [
            index,
            HoldingsIndex::start(&node.state(), FabricStart::Clean),
        ] {
            assert!(!asked(&index, &other, &other_at));
            assert!(index.rehash_due().is_empty());
        }
        touch(&other_at, 2_000);
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        assert!(!asked(&index, &other, &other_at));
        assert_eq!(index.rehash_due(), [other]);
    }

    #[test]
    fn a_file_that_cannot_be_hashed_waits_for_a_change() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let (key, path) = node.in_place(&index, "north", b"north");
        let kept = path.with_extension("kept");
        std::fs::rename(&path, &kept).unwrap();
        symlink(&kept, &path).unwrap();
        assert!(!asked(&index, &key, &path));
        assert_eq!(index.rehash_due(), from_ref(&key));
        let read = index.rehash(&key, |_| true);
        assert!(matches!(read, Err(IndexError::Pass(SidecarError::Read(_)))));
        assert_eq!(state(&index, &key), State::Unverified);
        assert!(index.rehash_due().is_empty(), "not again and again");

        assert!(!asked(&index, &key, &path));
        assert!(index.rehash_due().is_empty(), "nor for every request");

        // it opens again: whatever was in the way (a descriptor, a right to read) is gone
        std::fs::rename(&kept, &path).unwrap();
        assert!(!asked(&index, &key, &path));
        assert_eq!(index.rehash_due(), from_ref(&key));

        std::fs::remove_file(&path).unwrap();
        assert!(index.rehash(&key, |_| true).is_err());
        assert_eq!(state(&index, &key), State::DiskAbsent);
        std::fs::write(&path, b"north").unwrap();
        assert!(!asked(&index, &key, &path));
        assert_eq!(index.rehash_due(), from_ref(&key));

        // a disk that gives no bytes: read once, until the file is another
        let now = Tuple::of(&std::fs::metadata(&path).unwrap());
        let failed = |tuple| {
            let mut inner = index.lock();
            let open = inner.open.as_mut().unwrap();
            open.unreadable.insert(key.to_string(), Some(tuple));
        };
        failed(now);
        assert!(!asked(&index, &key, &path));
        assert!(index.rehash_due().is_empty());
        failed(Tuple { ino: 0, ..now });
        assert!(!asked(&index, &key, &path));
        assert_eq!(index.rehash_due(), from_ref(&key));
    }

    #[test]
    fn nothing_is_written_without_a_state_change() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let (north, path) = node.in_place(&index, "north", b"north");
        let pulled = pull("tree", b"tree");
        index.put([pulled.clone()]).unwrap();
        let stamp = node.stamp();
        // a job running, 100 requests, every read
        assert!(!index.put([pulled.clone()]).unwrap());
        assert!(index.settle_due().unwrap().is_empty() && index.names().unwrap().len() == 3);
        for _ in 0..100 {
            assert!(asked(&index, &north, &path));
        }
        assert!(index.rehash_due().is_empty() && index.list().unwrap().len() == 2);
        assert!(!index.remove(&key(7, "away", "1")).unwrap());
        HoldingsIndex::start(&node.state(), FabricStart::Clean);
        assert_eq!(node.stamp(), stamp);

        touch(&path, 1_000);
        assert!(!asked(&index, &north, &path));
        let changed = node.stamp();
        assert_ne!(changed, stamp, "one write for the change");
        for seconds in 1..100 {
            touch(&path, seconds);
            assert!(!asked(&index, &north, &path));
        }
        HoldingsIndex::start(&node.state(), FabricStart::Unclean);
        assert_eq!(node.stamp(), changed, "it was unverified already");
    }

    /// §22 C1: a release that knew more wrote the file, and this one is a rollback.
    #[test]
    fn an_unknown_key_and_an_unread_record_are_kept_as_their_bytes() {
        let node = Node::new();
        let index = HoldingsIndex::open(&node.state());
        index.put([pull("north", b"north")]).unwrap();
        let mut text = std::fs::read_to_string(node.file()).unwrap();
        // no reader of ours holds this number
        let later = r#"{"state":"leased","n":1e999, "x":[ 1 ]}"#;
        text = text.replacen(
            "\"holdings\":{",
            &format!(
                r#""lease":{{"a": 1e999}},"holdings":{{"what":7,"{}:south@1":{later},"#,
                "07".repeat(32)
            ),
            1,
        );
        text = text.replacen("\"kind\"", "\"hint\": [1e999 ],\"kind\"", 1);
        std::fs::write(node.file(), &text).unwrap();

        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        assert_eq!(index.list().unwrap().len(), 1, "passed over");
        index
            .landed(&key(7, "north", "1"), &sha256(b"north"))
            .unwrap();
        index.put([pull("east", b"east")]).unwrap();
        let text = std::fs::read_to_string(node.file()).unwrap();
        for kept in [
            r#""lease":{"a": 1e999}"#,
            r#""what":7"#,
            later,
            r#""hint":[1e999 ]"#,
        ] {
            assert_eq!(text.matches(kept).count(), 1, "{kept} in {text}");
        }
        assert_eq!(HoldingsIndex::open(&node.state()).list().unwrap().len(), 2);

        // nor does this release put one of its own there, or remove it: all or none
        let south = pull("south", b"south");
        let both = [pull("west", b"west"), south.clone()];
        assert!(matches!(index.put(both), Err(IndexError::Unread)));
        assert!(matches!(index.remove(&south.0), Err(IndexError::Unread)));
        assert_eq!(index.get(&south.0).unwrap(), None);
        assert_eq!(std::fs::read_to_string(node.file()).unwrap(), text);
    }

    #[test]
    fn an_invalid_file_is_moved_aside_whole_and_nothing_is_held() {
        let node = Node::new();
        let outside = node.0.path().join("outside");
        std::fs::write(&outside, br#"{"schema":1,"holdings":{}}"#).unwrap();
        let big = format!(
            "{{\"schema\":1,\"x\":\"{}\"}}",
            "x".repeat(MAX_FILE as usize)
        );
        let texts = [
            "",
            "not JSON",
            "[]",
            "{}",
            r#"{"schema":2,"holdings":{}}"#,
            r#"{"schema":1,"holdings":[]}"#,
            &big,
        ];
        for (n, text) in texts.iter().enumerate() {
            std::fs::write(node.file(), text).unwrap();
            let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
            assert!(index.list().unwrap().is_empty());
            assert!(!node.file().exists(), "{n}: nothing is written for it");
            let aside = node
                .state()
                .join(format!("{DATASETS_FILE}.invalid-{}", n + 1));
            assert_eq!(std::fs::read_to_string(aside).unwrap(), *text);
        }
        symlink(&outside, node.file()).unwrap();
        assert!(HoldingsIndex::open(&node.state())
            .list()
            .unwrap()
            .is_empty());
        std::fs::create_dir(node.file()).unwrap();
        let index = HoldingsIndex::open(&node.state());
        index.put([pull("north", b"north")]).unwrap();
        assert!(outside.is_file(), "the link was moved, not its file");
        assert_eq!(HoldingsIndex::open(&node.state()).list().unwrap().len(), 1);
    }

    /// `EIO`, no descriptor left, a directory not there yet: the file may be a good one.
    #[test]
    fn a_file_that_cannot_be_read_is_read_later_and_the_start_s_rules_wait_for_it() {
        let node = Node::new();
        let written = HoldingsIndex::open(&node.state());
        let (north, path) = node.in_place(&written, "north", b"north");
        let away = node.0.path().join("away");
        std::fs::rename(node.state(), &away).unwrap();
        std::fs::write(node.state(), b"").unwrap(); // ENOTDIR

        let index = HoldingsIndex::start(&node.state(), FabricStart::Unclean);
        assert!(matches!(index.list(), Err(IndexError::Read(_))));
        assert!(matches!(
            index.put([pull("south", b"south")]),
            Err(IndexError::Read(_))
        ));
        assert!(!asked(&index, &north, &path) && index.rehash_due().is_empty());

        std::fs::remove_file(node.state()).unwrap();
        std::fs::rename(&away, node.state()).unwrap();
        wait_out(&index);
        assert_eq!(index.rehash_due(), from_ref(&north));
        assert_eq!(node.stored(&north), "unverified");
    }

    /// A LAN request costs no read of a file that just could not be read, or moved aside.
    #[test]
    fn a_failed_read_is_not_done_again_for_every_call() {
        let node = Node::new();
        let index = HoldingsIndex::open(&node.state());
        let (north, path) = node.in_place(&index, "north", b"north");
        let good = std::fs::read(node.file()).unwrap();
        std::fs::write(node.file(), "not JSON").unwrap();
        let aside = |n| node.state().join(format!("{INVALID}{n}"));
        (1..=MOVE_ASIDE_TRIES).for_each(|n| std::fs::write(aside(n), "").unwrap());
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let refused = || matches!(index.list(), Err(IndexError::NotMovedAside(_)));
        assert!(refused());
        assert!(matches!(index.names(), Err(IndexError::NotMovedAside(_))));

        // the file is a good one now, and is not looked at
        std::fs::write(node.file(), good).unwrap();
        assert!(!asked(&index, &north, &path) && refused());
        assert!(index.rehash_due().is_empty() && index.remove(&north).is_err());
        // it is after the wait, and a failure then begins another
        std::fs::remove_file(node.file()).unwrap();
        std::fs::create_dir(node.file()).unwrap();
        wait_out(&index);
        assert!(!asked(&index, &north, &path));
        std::fs::remove_dir(node.file()).unwrap();
        assert!(refused());
        wait_out(&index);
        assert!(index.list().unwrap().is_empty());
    }

    #[test]
    fn a_write_that_fails_refuses_what_was_asked_and_is_owed_for_what_was_found() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let (north, path) = node.in_place(&index, "north", b"north");
        let held = index.list().unwrap();
        // no file can be renamed over a directory
        std::fs::remove_file(node.file()).unwrap();
        std::fs::create_dir_all(node.file().join("x")).unwrap();
        assert!(matches!(
            index.put([pull("south", b"south")]),
            Err(IndexError::Write(_))
        ));
        assert!(matches!(index.remove(&north), Err(IndexError::Write(_))));
        assert_eq!(index.list().unwrap(), held);

        touch(&path, 1_000);
        assert!(!asked(&index, &north, &path));
        assert_eq!(state(&index, &north), State::Unverified);
        assert_eq!(index.rehash_due(), from_ref(&north));
        std::fs::remove_dir_all(node.file()).unwrap();
        assert_eq!(index.rehash_due(), from_ref(&north), "and the write owed");
        assert_eq!(node.stored(&north), "unverified");
        let stamp = node.stamp();
        index.rehash_due();
        assert_eq!(node.stamp(), stamp);
    }

    #[test]
    fn a_held_file_s_record_gives_way_only_to_the_same_file() {
        let node = Node::new();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        let (north, path) = node.in_place(&index, "north", b"north");
        let origin =
            |bytes| Holding::of(&entry("north", "1", bytes), State::Present, Place::Origin);
        let refused = |holding: Holding| {
            let before = index.list().unwrap();
            // all or none: the new record beside it is not kept either
            let both = [pull("beside", b"beside"), (north.clone(), holding)];
            assert!(matches!(index.put(both), Err(IndexError::Held)));
            assert_eq!(index.list().unwrap(), before);
        };
        refused(pull("north", b"north").1);
        refused(origin(b"other bytes"));
        // registered again where the disk is mounted now; then copied into the tree
        let in_place = index.get(&north).unwrap().unwrap();
        let Place::InPlace { tuple, .. } = in_place.place else {
            panic!("not in place");
        };
        let moved = Holding {
            place: Place::InPlace {
                path: path.with_extension("moved"),
                tuple,
            },
            ..in_place
        };
        assert!(index.put([(north.clone(), moved.clone())]).unwrap());
        assert!(index.put([(north.clone(), origin(b"north"))]).unwrap());
        // the tree's file would be lost track of
        refused(moved);
        refused(origin(b"other bytes"));
        assert!(index.remove(&north).unwrap());
        assert!(index.put([pull("north", b"other bytes")]).unwrap());
        assert!(index.put([pull("north", b"north")]).unwrap(), "a pull anew");
    }

    #[test]
    fn a_record_the_next_start_would_pass_over_is_never_written() {
        use std::os::unix::ffi::OsStrExt;
        let node = Node::new();
        let index = HoldingsIndex::open(&node.state());
        let tuple = || Some(Tuple::of(&std::fs::metadata("/").unwrap()));
        let place = |path: &Path| Place::InPlace {
            path: path.to_owned(),
            tuple: tuple(),
        };
        let at = |path: &str| place(Path::new(path));
        let good = pull("north", b"north").1;
        let with = |f: &dyn Fn(&mut Holding)| {
            let mut h = Holding {
                state: State::Present,
                ..good.clone()
            };
            f(&mut h);
            h
        };
        let long = format!("/{}", "x".repeat(MAX_PATH));
        let not_utf8 = std::ffi::OsStr::from_bytes(b"/mnt/\xff");
        let bad: [(&str, Holding); 19] = [
            ("sha256", with(&|h| h.sha256 = "../../x".into())),
            ("blake3", with(&|h| h.blake3 = "x".into())),
            ("bytes", with(&|h| h.ob_log = 9)),
            (
                "outboard_sha256",
                with(&|h| h.outboard_sha256 = "A".repeat(64)),
            ),
            ("bytes", with(&|h| h.bytes = 0)),
            ("bytes", with(&|h| h.bytes = u64::MAX)),
            ("state", with(&|h| h.state = State::Unverified)),
            ("state", with(&|h| h.state = State::DiskAbsent)),
            (
                "state",
                with(&|h| (h.place, h.state) = (at("/x"), State::Partial)),
            ),
            (
                "state",
                with(&|h| {
                    h.place = Place::InPlace {
                        path: "/x".into(),
                        tuple: None,
                    }
                }),
            ),
            ("path", with(&|h| h.place = at("x.zim"))),
            ("path", with(&|h| h.place = at("/mnt/../etc/shadow"))),
            ("path", with(&|h| h.place = at("/mnt/\0"))),
            ("path", with(&|h| h.place = at(&long))),
            ("path", with(&|h| h.place = place(Path::new(not_utf8)))),
            ("consent", with(&|h| h.consent = Some("yes".into()))),
            ("job", with(&|h| h.job = Some("job-".into()))),
            ("job", with(&|h| h.job = Some("job-a b".into()))),
            (
                "job",
                with(&|h| h.job = Some(format!("job-{}", "a".repeat(125)))),
            ),
        ];
        for (field, holding) in bad {
            match index.put([(key(7, "north", "1"), holding)]) {
                Err(IndexError::Record(f)) => assert_eq!(f, field),
                other => panic!("{field}: {other:?}"),
            }
        }
        for (id, version) in [("../x", "1"), ("north", "1/2"), ("", "1"), ("a@b", "1")] {
            let put = index.put([(key(7, id, version), good.clone())]);
            assert!(matches!(put, Err(IndexError::Record("id or version"))));
        }
        // over what a start reads back
        let many = (0..300).map(|n| {
            let path = format!("/{n}/{}", "x".repeat(4_000));
            (key(7, &n.to_string(), "1"), with(&|h| h.place = at(&path)))
        });
        assert!(matches!(index.put(many), Err(IndexError::TooLarge)));
        assert!(index.list().unwrap().is_empty() && !node.file().exists());

        // nor read, when another program wrote it
        index.put([(key(7, "north", "1"), good)]).unwrap();
        let mut json = node.json();
        json["holdings"][key(7, "north", "1").to_string()]["sha256"] = json!("../../../x");
        std::fs::write(node.file(), json.to_string()).unwrap();
        let index = HoldingsIndex::start(&node.state(), FabricStart::Clean);
        assert!(index.list().unwrap().is_empty());
    }
}
