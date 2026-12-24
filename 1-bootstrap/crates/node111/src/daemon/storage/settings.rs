//! Layer 8 (`os/8-storage/README.md` §15.1's table and its rules; §22 C1, D3; row D9):
//! `state/storage.json`, every Layer 8 setting and the hashes of its consents: [`load`] and
//! [`update`], and the typed values between them. The routes and their refusals (`loopback_only`,
//! `needs_hub`, `lan_off`, `consent_required`) are rows D14, D21 and D26; the budget that reads
//! `keep_bytes` and writes `keep_default` is row D10.
//!
//! **The file**: JSON `{"schema": 1, …}` in the contract's nesting (`caps.agent` is
//! `{"caps": {"agent": …}}`; the consent hashes sit under `consents`), mode 0600, written atomically
//! (`util::fs::atomic_write`) and **only on a change**: [`update`] writes nothing when every key
//! reads as it did before the caller's change. Absent ⇒ every default, and no file exists until the
//! first real change. Only a key that was set is written; one never set follows the running
//! release's default.
//!
//! **Kept, never dropped** (§15.1; §22 C1: a rollback to an older release never drops a consent).
//! Every entry is held as its bytes ([`RawValue`]) and written back byte for byte until its own key
//! is set. An unknown key, at the top or inside a group, is ignored and never makes the file
//! invalid. A value that is not one of its key's values (a later release's) reads as that key's
//! default, for a switch or a consent off, and stays stored until that key is set. An element of
//! `update_without_copy` this release cannot read is kept beside the ones it can.
//!
//! **Moved aside** (the `state/relay.json` rule): a file that is not a small regular file (a
//! symlink, a directory, a FIFO, over [`MAX_FILE`]), not JSON, or not a `"schema": 1` object is
//! renamed to `storage.json.invalid-<n>` by the read that finds it (never deleted; a symlink is
//! moved itself, never followed) and every default holds, so every switch is off and asks again. If
//! it cannot be moved it stays, said once and not at every read, and [`update`] refuses to write
//! over it. A later release that only adds keys therefore keeps `"schema": 1`.
//!
//! **A file that cannot be read** (`EMFILE`, `EIO`, …) may be a valid one: [`load`] and [`update`]
//! return [`ReadError`], and nothing is moved, written or concluded.
//!
//! **Consents.** A serving switch is read through [`StorageSettings::serves`] only, which needs the
//! hash recorded for it to be the hash of the text owed now (§15.2: a changed text asks again), so
//! a switch written by hand without its consent stays off. No text here (a log line, an error, `Debug`) carries a
//! value read from the file.
//!
//! **Never adds** (§1 rule 2): a file until the first real change, a watcher, a timer, a task, a
//! write without a change. Each call reads the file once and blocks on it: a route calls it off the
//! async runtime, and a step of the pass, which adds no file read (`daemon::housekeeping`), keeps a
//! copy.

use crate::daemon::fabric::json::parse_node_id;
use crate::daemon::state::service::Class;
use id111::keyset::NodeId;
use serde::{Deserialize, Serialize};
use serde_json::value::{to_raw_value, RawValue};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// File name inside the daemon's `state/` directory.
pub const STORAGE_FILE: &str = "storage.json";
/// File schema.
pub const SCHEMA: u64 = 1;
/// Largest file read back, checked before it is read; [`update`] never writes a larger one.
pub const MAX_FILE: u64 = 64 * 1024;
/// Largest byte figure: the largest integer a JSON reader holds exactly (2^53 − 1; the page is
/// one).
pub const MAX_BYTES: u64 = (1 << 53) - 1;
/// `logs.max_file_bytes` default (§13.8): 4 MiB.
pub const DEFAULT_LOG_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// `origin.max_streams` default (§7.2).
pub const DEFAULT_MAX_STREAMS: u8 = 4;
/// `origin.max_streams` ceiling.
pub const MAX_STREAMS: u8 = 16;
/// Most publishers in `follow`, and in `sources`.
pub const MAX_PUBLISHERS: usize = 64;
/// Most origin URLs per publisher in `sources`.
pub const MAX_SOURCE_URLS: usize = 8;
/// Longest origin URL in `sources`.
pub const MAX_SOURCE_URL: usize = 512;
/// Most entries in `update_without_copy` (one release has at most two).
pub const MAX_UPDATE_WITHOUT_COPY: usize = 16;
/// Longest release name in `update_without_copy` (the contract's `maxLength`).
pub const MAX_RELEASE: usize = 64;
/// Attempts at a free `storage.json.invalid-<n>` name.
const MOVE_ASIDE_TRIES: u32 = 1000;

const KEEP_BYTES: &str = "keep_bytes";
const KEEP_DEFAULT: &str = "keep_default";
const CAPS_AGENT: &str = "caps.agent";
const CAPS_HEAL: &str = "caps.heal";
const LOG_MAX_FILE_BYTES: &str = "logs.max_file_bytes";
const FOLLOW: &str = "follow";
const SOURCES: &str = "sources";
const ORIGIN_MAX_STREAMS: &str = "origin.max_streams";
const UPDATE_WITHOUT_COPY: &str = "update_without_copy";

/// The line last said about each invalid file that could not be moved aside, until that path reads
/// well or its file is moved: a read-only filesystem is said once, not at every read. One entry per
/// `state/` directory.
type Stuck = BTreeMap<PathBuf, String>;

/// Serialises every read, move and write of the file in this process: a read that found an invalid
/// file never moves aside the good one a writer put there meanwhile.
static FILE_LOCK: Mutex<Stuck> = Mutex::new(BTreeMap::new());

fn file_lock() -> MutexGuard<'static, Stuck> {
    FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- values

/// A value refused by a setter (`400 bad_request`): the key and what it takes, never the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsError {
    /// The key, dotted as in §15.1.
    pub key: &'static str,
    /// What it takes.
    pub takes: &'static str,
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} takes {}", self.key, self.takes)
    }
}

impl std::error::Error for SettingsError {}

fn refuse(key: &'static str) -> SettingsError {
    let takes = match key {
        LOG_MAX_FILE_BYTES => "1 to 2^53 - 1 bytes",
        FOLLOW => "at most 64 publishers",
        SOURCES => {
            "at most 64 publishers, each with at most 8 http:// or https:// URLs of at most 512 \
             characters, without a user name, a query or a fragment"
        }
        ORIGIN_MAX_STREAMS => "1 to 16",
        UPDATE_WITHOUT_COPY => "a release name of 1 to 64 characters and a consent hash",
        KEEP_BYTES | KEEP_DEFAULT | CAPS_AGENT | CAPS_HEAL => "at most 2^53 - 1 bytes",
        _ => "a consent hash of 64 lowercase hex",
    };
    SettingsError { key, takes }
}

/// The serving switches (§15.1 `origin.*`), each on only with its own consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// `origin.datasets`: consent `datasets_serve`.
    Datasets,
    /// `origin.components`: consent `components_serve`.
    Components,
    /// `origin.termux`, the tick under `origin.components` (§11.5): consent `components_serve` with
    /// addon `termux`, another text and so another hash.
    Termux,
}

impl Switch {
    /// Every switch.
    pub const ALL: [Switch; 3] = [Switch::Datasets, Switch::Components, Switch::Termux];

    fn key(self) -> &'static str {
        match self {
            Switch::Datasets => "origin.datasets",
            Switch::Components => "origin.components",
            Switch::Termux => "origin.termux",
        }
    }

    fn consent_key(self) -> &'static str {
        match self {
            Switch::Datasets => "consents.datasets_serve",
            Switch::Components => "consents.components_serve",
            Switch::Termux => "consents.components_serve_termux",
        }
    }
}

/// The hash of each serving consent's text as it would be shown now (§15.2; row D19 renders them).
/// `None` where the switch is not offered: it reads off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Owed<'a> {
    /// `datasets_serve`.
    pub datasets: Option<&'a str>,
    /// `components_serve`.
    pub components: Option<&'a str>,
    /// `components_serve` with addon `termux`.
    pub termux: Option<&'a str>,
}

impl<'a> Owed<'a> {
    fn of(&self, switch: Switch) -> Option<&'a str> {
        match switch {
            Switch::Datasets => self.datasets,
            Switch::Components => self.components,
            Switch::Termux => self.termux,
        }
    }
}

/// One of the two encrypted stores (the contract's `StorageStore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageStore {
    /// `fabric/store.db`.
    Fabric,
    /// `node/state.db`.
    NodeState,
}

/// One accepted `update_without_copy` (§13.6 (5)): this release may migrate this store without a
/// rollback copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateWithoutCopy {
    /// The release the consent named.
    pub release: String,
    /// The store it named.
    pub store: StorageStore,
    /// The hash of the text the human accepted.
    pub hash: String,
}

impl UpdateWithoutCopy {
    /// A stored element; `None` when this release cannot read it.
    fn parse(raw: &RawValue) -> Option<UpdateWithoutCopy> {
        let e: UpdateWithoutCopy = serde_json::from_str(raw.get()).ok()?;
        e.valid().then_some(e)
    }

    fn valid(&self) -> bool {
        (1..=MAX_RELEASE).contains(&self.release.len())
            && self.release.bytes().all(|b| b.is_ascii_graphic())
            && is_sha256_hex(&self.hash)
    }
}

/// The contract's `Sha256Hex`.
fn is_sha256_hex(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// An origin URL a human typed (§7.4, §7.3 (2)): `https://` or `http://`, a host, no user name (it
/// would be shown with the settings), no query or fragment (names are appended to it). Returned
/// without its trailing `/`.
fn check_source(url: &str) -> Option<String> {
    if url.len() > MAX_SOURCE_URL
        || !url.bytes().all(|b| b.is_ascii_graphic())
        || url.contains(['?', '#', '@'])
    {
        return None;
    }
    let uri: ureq::http::Uri = url.parse().ok()?;
    let http = matches!(uri.scheme_str(), Some("https" | "http"));
    let host = uri.host().is_some_and(|h| !h.is_empty());
    (http && host).then(|| url.trim_end_matches('/').to_string())
}

/// `follow` as held: first occurrences in order, at most [`MAX_PUBLISHERS`].
fn normalise_follow(ids: impl ExactSizeIterator<Item = Option<NodeId>>) -> Option<Vec<NodeId>> {
    if ids.len() > MAX_PUBLISHERS {
        return None;
    }
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let id = id?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Some(out)
}

/// One publisher's `sources` as held: checked, first occurrences in order.
fn normalise_urls<'a>(urls: impl ExactSizeIterator<Item = Option<&'a str>>) -> Option<Vec<String>> {
    if urls.len() > MAX_SOURCE_URLS {
        return None;
    }
    let mut out = Vec::with_capacity(urls.len());
    for url in urls {
        let url = check_source(url?)?;
        if !out.contains(&url) {
            out.push(url);
        }
    }
    Some(out)
}

fn parse_follow(v: &Value) -> Option<Vec<NodeId>> {
    normalise_follow(
        v.as_array()?
            .iter()
            .map(|e| e.as_str().and_then(parse_node_id)),
    )
}

fn parse_sources(v: &Value) -> Option<BTreeMap<NodeId, Vec<String>>> {
    let map = v.as_object()?;
    if map.len() > MAX_PUBLISHERS {
        return None;
    }
    let mut out = BTreeMap::new();
    for (publisher, urls) in map {
        let urls = normalise_urls(urls.as_array()?.iter().map(Value::as_str))?;
        out.insert(parse_node_id(publisher)?, urls);
    }
    out.retain(|_, urls| !urls.is_empty());
    Some(out)
}

/// A byte figure that may be `null`.
fn parse_bytes(v: &Value) -> Option<Option<u64>> {
    match v {
        Value::Null => Some(None),
        _ => v.as_u64().filter(|&n| n <= MAX_BYTES).map(Some),
    }
}

// ---------------------------------------------------------------- the settings

/// A stored value that is not one of its key's values: read as the key's default, kept as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Unread;

type Raw = BTreeMap<String, Box<RawValue>>;

/// The members of a stored object; `None` when it is not one.
fn members(v: &RawValue) -> Option<Raw> {
    serde_json::from_str(v.get()).ok()
}

/// The settings of `state/storage.json` (§15.1): every entry but `schema` as its bytes, each typed
/// value read from them.
#[derive(Clone, Default)]
pub struct StorageSettings {
    entries: Raw,
}

impl std::fmt::Debug for StorageSettings {
    /// The names of the entries only: a value written by hand may hold anything.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.entries.keys()).finish()
    }
}

/// What every key reads. A change is a difference here (§15.1 "only on a change"); replacing a
/// value this release cannot read is one, even by the default it read as.
#[derive(PartialEq)]
struct Reading {
    bytes: [Result<Option<u64>, Unread>; 4],
    log_max_file_bytes: Result<u64, Unread>,
    follow: Result<Vec<NodeId>, Unread>,
    sources: Result<BTreeMap<NodeId, Vec<String>>, Unread>,
    switches: [Result<bool, Unread>; 3],
    consents: [Result<Option<String>, Unread>; 3],
    max_streams: Result<u8, Unread>,
    update_without_copy: Result<Vec<String>, Unread>,
}

impl StorageSettings {
    // ---- the stored entries

    /// The bytes stored at `key`: an entry, or the member after its dot of that entry's object.
    fn raw(&self, key: &str) -> Result<Option<Box<RawValue>>, Unread> {
        let Some((group, member)) = key.split_once('.') else {
            return Ok(self.entries.get(key).cloned());
        };
        match self.entries.get(group) {
            None => Ok(None),
            Some(v) => Ok(members(v).ok_or(Unread)?.remove(member)),
        }
    }

    /// The value at `key` through `parse`; `default` when absent.
    fn read<T>(
        &self,
        key: &str,
        default: T,
        parse: impl FnOnce(&Value) -> Option<T>,
    ) -> Result<T, Unread> {
        match self.raw(key)? {
            None => Ok(default),
            // a value serde_json cannot hold (a number past `f64`, deep nesting) is unread too
            Some(raw) => serde_json::from_str(raw.get())
                .ok()
                .as_ref()
                .and_then(parse)
                .ok_or(Unread),
        }
    }

    /// Store `value` at `key` (`None`: remove it, and a group it leaves empty). The other members
    /// of its group keep their bytes; a group that is not an object is replaced.
    fn put(
        &mut self,
        key: &'static str,
        value: Option<&(impl Serialize + ?Sized)>,
    ) -> Result<(), SettingsError> {
        // serialising these values never fails; were it to, the change is refused
        let value = match value {
            Some(v) => Some(to_raw_value(v).map_err(|_| refuse(key))?),
            None => None,
        };
        let (name, value) = match key.split_once('.') {
            None => (key, value),
            Some((group, member)) => {
                let mut m = self
                    .entries
                    .get(group)
                    .and_then(|v| members(v))
                    .unwrap_or_default();
                match value {
                    Some(v) => m.insert(member.to_string(), v),
                    None => m.remove(member),
                };
                let m = (!m.is_empty()).then(|| to_raw_value(&m)).transpose();
                (group, m.map_err(|_| refuse(key))?)
            }
        };
        match value {
            Some(v) => self.entries.insert(name.to_string(), v),
            None => self.entries.remove(name),
        };
        Ok(())
    }

    fn reading(&self) -> Reading {
        Reading {
            bytes: [KEEP_BYTES, KEEP_DEFAULT, CAPS_AGENT, CAPS_HEAL].map(|k| self.bytes(k)),
            log_max_file_bytes: self.read_log_max_file_bytes(),
            follow: self.read_follow(),
            sources: self.read_sources(),
            switches: Switch::ALL.map(|s| self.stored(s)),
            consents: Switch::ALL.map(|s| self.read_consent(s)),
            max_streams: self.read_max_streams(),
            update_without_copy: self
                .copies()
                .map(|l| l.iter().map(|r| r.get().to_string()).collect()),
        }
    }

    // ---- the budget (§4.2, §13.8)

    fn bytes(&self, key: &str) -> Result<Option<u64>, Unread> {
        self.read(key, None, parse_bytes)
    }

    fn set_bytes(&mut self, key: &'static str, bytes: Option<u64>) -> Result<(), SettingsError> {
        if bytes.is_some_and(|n| n > MAX_BYTES) {
            return Err(refuse(key));
        }
        if self.bytes(key) == Ok(bytes) {
            return Ok(());
        }
        self.put(key, bytes.as_ref())
    }

    /// `keep_bytes`: the node's one budget, or `None` for `keep_default` (§4.2 item 1).
    pub fn keep_bytes(&self) -> Option<u64> {
        self.bytes(KEEP_BYTES).unwrap_or_default()
    }

    /// Set `keep_bytes`.
    pub fn set_keep_bytes(&mut self, bytes: Option<u64>) -> Result<(), SettingsError> {
        self.set_bytes(KEEP_BYTES, bytes)
    }

    /// `keep_default`, the install-time figure; `None` until row D10 computed it (§4.2 item 1), or
    /// when this release cannot read the one stored: D10 then runs on a figure it does not store.
    pub fn keep_default(&self) -> Option<u64> {
        self.bytes(KEEP_DEFAULT).unwrap_or_default()
    }

    /// Record `keep_default` once: whatever is already there stays, a value this release cannot read
    /// included (§15.1 "nobody: an install-time fact").
    pub fn init_keep_default(&mut self, bytes: u64) -> Result<(), SettingsError> {
        match self.bytes(KEEP_DEFAULT) {
            Ok(None) => self.set_bytes(KEEP_DEFAULT, Some(bytes)),
            Ok(Some(_)) | Err(Unread) => Ok(()),
        }
    }

    /// `caps.agent` or `caps.heal`: a class's cap, or `None` for its share (§4.2 item 3).
    pub fn cap(&self, class: Class) -> Option<u64> {
        self.bytes(cap_key(class)).unwrap_or_default()
    }

    /// Set a class's cap.
    pub fn set_cap(&mut self, class: Class, bytes: Option<u64>) -> Result<(), SettingsError> {
        self.set_bytes(cap_key(class), bytes)
    }

    fn read_log_max_file_bytes(&self) -> Result<u64, Unread> {
        self.read(LOG_MAX_FILE_BYTES, DEFAULT_LOG_MAX_FILE_BYTES, |v| {
            v.as_u64().filter(|n| (1..=MAX_BYTES).contains(n))
        })
    }

    /// `logs.max_file_bytes`: the size past which a child's log rotates (§13.8).
    pub fn log_max_file_bytes(&self) -> u64 {
        self.read_log_max_file_bytes()
            .unwrap_or(DEFAULT_LOG_MAX_FILE_BYTES)
    }

    /// Set `logs.max_file_bytes` (at least 1).
    pub fn set_log_max_file_bytes(&mut self, bytes: u64) -> Result<(), SettingsError> {
        if !(1..=MAX_BYTES).contains(&bytes) {
            return Err(refuse(LOG_MAX_FILE_BYTES));
        }
        if self.read_log_max_file_bytes() == Ok(bytes) {
            return Ok(());
        }
        self.put(LOG_MAX_FILE_BYTES, Some(&bytes))
    }

    // ---- whom a node trusts and asks (§6.2, §7.4)

    fn read_follow(&self) -> Result<Vec<NodeId>, Unread> {
        self.read(FOLLOW, Vec::new(), parse_follow)
    }

    /// `follow`: the publishers trusted beside the home hub (§6.2).
    pub fn follow(&self) -> Vec<NodeId> {
        self.read_follow().unwrap_or_default()
    }

    /// Replace `follow` (first occurrences kept, at most [`MAX_PUBLISHERS`]).
    pub fn set_follow(&mut self, publishers: &[NodeId]) -> Result<(), SettingsError> {
        let new = normalise_follow(publishers.iter().copied().map(Some)).ok_or(refuse(FOLLOW))?;
        let hex: Vec<String> = new.iter().map(hex).collect();
        if self.read_follow() == Ok(new) {
            return Ok(());
        }
        self.put(FOLLOW, Some(&hex))
    }

    fn read_sources(&self) -> Result<BTreeMap<NodeId, Vec<String>>, Unread> {
        self.read(SOURCES, BTreeMap::new(), parse_sources)
    }

    /// `sources`: the origin URLs asked for a publisher's files after the home hub, in order
    /// (§7.4), each without a trailing `/`. Untrusted strings.
    pub fn sources(&self) -> BTreeMap<NodeId, Vec<String>> {
        self.read_sources().unwrap_or_default()
    }

    /// Replace `sources` (a publisher with no URL is dropped, a URL given twice kept once).
    pub fn set_sources(
        &mut self,
        sources: &BTreeMap<NodeId, Vec<String>>,
    ) -> Result<(), SettingsError> {
        if sources.len() > MAX_PUBLISHERS {
            return Err(refuse(SOURCES));
        }
        let mut new = BTreeMap::new();
        for (publisher, urls) in sources {
            let urls =
                normalise_urls(urls.iter().map(|u| Some(u.as_str()))).ok_or(refuse(SOURCES))?;
            if !urls.is_empty() {
                new.insert(*publisher, urls);
            }
        }
        if self.read_sources().as_ref() == Ok(&new) {
            return Ok(());
        }
        let by_hex: BTreeMap<String, &Vec<String>> = new.iter().map(|(p, u)| (hex(p), u)).collect();
        self.put(SOURCES, Some(&by_hex))
    }

    // ---- serving (§7.2, §11.2, §15.1 `origin.*`)

    /// A switch as stored, whatever its consent. Private: every reader goes through
    /// [`StorageSettings::serves`].
    fn stored(&self, switch: Switch) -> Result<bool, Unread> {
        self.read(switch.key(), false, Value::as_bool)
    }

    fn read_consent(&self, switch: Switch) -> Result<Option<String>, Unread> {
        self.read(switch.consent_key(), None, |v| match v {
            Value::Null => Some(None),
            Value::String(h) if is_sha256_hex(h) => Some(Some(h.clone())),
            _ => None,
        })
    }

    /// Whether `switch` is on now: stored on, with the hash recorded for it the one of the text
    /// owed now (§15.2); `origin.termux` only while `origin.components` is on too. The hub role and
    /// LAN sharing are the caller's to check.
    pub fn serves(&self, switch: Switch, owed: &Owed<'_>) -> bool {
        self.stored(switch) == Ok(true)
            && owed.of(switch).is_some_and(|h| self.consented(switch, h))
            && (switch != Switch::Termux || self.serves(Switch::Components, owed))
    }

    /// Whether the hash recorded for `switch` is `owed` (the route asks when it is not).
    pub fn consented(&self, switch: Switch, owed: &str) -> bool {
        self.read_consent(switch)
            .is_ok_and(|h| h.as_deref() == Some(owed))
    }

    /// Set a switch as stored. On, it serves only with its consent recorded
    /// ([`StorageSettings::record_consent`]); off forgets that consent, so the text is shown again
    /// before it next turns on (Layer 7's rule). `origin.components` off turns the tick under it
    /// off too: `origin.termux` is an addon of the same text (§15.2), so turning the switch on again
    /// never serves those files under a text that did not name them.
    pub fn set_switch(&mut self, switch: Switch, on: bool) -> Result<(), SettingsError> {
        if switch == Switch::Components && !on {
            self.set_switch(Switch::Termux, false)?;
        }
        if !on && self.read_consent(switch) != Ok(None) {
            self.put(switch.consent_key(), None::<&str>)?;
        }
        if self.stored(switch) == Ok(on) {
            return Ok(());
        }
        self.put(switch.key(), Some(&on))
    }

    /// Record the hash of the text a human accepted for `switch`.
    pub fn record_consent(&mut self, switch: Switch, hash: &str) -> Result<(), SettingsError> {
        let key = switch.consent_key();
        if !is_sha256_hex(hash) {
            return Err(refuse(key));
        }
        if self.consented(switch, hash) {
            return Ok(());
        }
        self.put(key, Some(hash))
    }

    fn read_max_streams(&self) -> Result<u8, Unread> {
        self.read(ORIGIN_MAX_STREAMS, DEFAULT_MAX_STREAMS, |v| {
            let n = u8::try_from(v.as_u64()?).ok()?;
            (1..=MAX_STREAMS).contains(&n).then_some(n)
        })
    }

    /// `origin.max_streams`: blob bodies served at once (§7.2).
    pub fn max_streams(&self) -> u8 {
        self.read_max_streams().unwrap_or(DEFAULT_MAX_STREAMS)
    }

    /// Set `origin.max_streams` (1 to 16).
    pub fn set_max_streams(&mut self, streams: u8) -> Result<(), SettingsError> {
        if !(1..=MAX_STREAMS).contains(&streams) {
            return Err(refuse(ORIGIN_MAX_STREAMS));
        }
        if self.read_max_streams() == Ok(streams) {
            return Ok(());
        }
        self.put(ORIGIN_MAX_STREAMS, Some(&streams))
    }

    // ---- updates without a rollback copy (§13.6 (5))

    /// The stored elements of `update_without_copy`, the ones this release cannot read included.
    fn copies(&self) -> Result<Vec<Box<RawValue>>, Unread> {
        match self.raw(UPDATE_WITHOUT_COPY)? {
            None => Ok(Vec::new()),
            Some(raw) => serde_json::from_str(raw.get()).map_err(|_| Unread),
        }
    }

    /// `update_without_copy`: the consents this release can read, oldest first. One holds only while
    /// its hash is that of the text owed now (§15.2), which its reader (row L5) compares.
    pub fn update_without_copy(&self) -> Vec<UpdateWithoutCopy> {
        self.copies()
            .unwrap_or_default()
            .iter()
            .filter_map(|r| UpdateWithoutCopy::parse(r))
            .collect()
    }

    /// Record one consent; it replaces an earlier one for the same release and store. Past
    /// [`MAX_UPDATE_WITHOUT_COPY`] the oldest is forgotten (that release asks again).
    pub fn record_update_without_copy(
        &mut self,
        consent: &UpdateWithoutCopy,
    ) -> Result<(), SettingsError> {
        if !consent.valid() {
            return Err(refuse(UPDATE_WITHOUT_COPY));
        }
        let mut list = self.copies().unwrap_or_default();
        if list
            .iter()
            .any(|r| UpdateWithoutCopy::parse(r).as_ref() == Some(consent))
        {
            return Ok(());
        }
        list.retain(|r| {
            UpdateWithoutCopy::parse(r)
                .is_none_or(|e| (&e.release, e.store) != (&consent.release, consent.store))
        });
        let over = (list.len() + 1).saturating_sub(MAX_UPDATE_WITHOUT_COPY);
        list.drain(..over);
        list.push(to_raw_value(consent).map_err(|_| refuse(UPDATE_WITHOUT_COPY))?);
        self.put(UPDATE_WITHOUT_COPY, Some(&list))
    }

    /// Forget every consent for `release`, once it is confirmed or reverted (§15.1).
    pub fn forget_update_without_copy(&mut self, release: &str) -> Result<(), SettingsError> {
        let Ok(mut list) = self.copies() else {
            return Ok(());
        };
        let held = list.len();
        list.retain(|r| {
            let e: Option<Value> = serde_json::from_str(r.get()).ok();
            e.is_none_or(|e| e.get("release").and_then(Value::as_str) != Some(release))
        });
        if list.len() == held {
            return Ok(());
        }
        self.put(UPDATE_WITHOUT_COPY, (!list.is_empty()).then_some(&list))
    }
}

fn cap_key(class: Class) -> &'static str {
    match class {
        Class::Agent => CAPS_AGENT,
        Class::Heal => CAPS_HEAL,
    }
}

fn hex(id: &NodeId) -> String {
    id111::encoding::hex_encode(id.as_bytes())
}

// ---------------------------------------------------------------- the file

/// The file path under the daemon's `state/` directory.
pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(STORAGE_FILE)
}

/// What [`load`] found.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// The settings to run with: every default when the file was absent or invalid.
    pub settings: StorageSettings,
    /// `Some` when a file was present but invalid.
    pub invalid: Option<Invalid>,
}

/// An invalid file (module doc).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid {
    /// Why (log-safe: no value from the file).
    pub why: String,
    /// Where it was moved; `None` when it could not be, and stays in place.
    pub moved_to: Option<PathBuf>,
}

/// Why the file could not be read (module doc). Log-safe: the I/O error's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadError(String);

impl From<std::io::Error> for ReadError {
    fn from(e: std::io::Error) -> ReadError {
        ReadError(e.to_string())
    }
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cannot read {STORAGE_FILE}: {}", self.0)
    }
}

impl std::error::Error for ReadError {}

/// Opens `p` to read it: never follows a symlink (`ELOOP`), never waits on a FIFO.
fn open_file(p: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(test)]
    if let Some(e) = tests::injected_open_error() {
        return Err(e);
    }
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(p)
}

/// The file's bytes: `Ok(None)` when absent, `Ok(Some(Err(why)))` when it is not a small regular
/// file. The size is checked on the open file before it is read, and at most [`MAX_FILE`] is read.
fn read_file(p: &Path) -> std::io::Result<Option<Result<Vec<u8>, String>>> {
    use std::io::{ErrorKind, Read};
    let not_small = || Ok(Some(Err("not a small regular file".to_string())));
    let file = match open_file(p) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        // a symlink (ELOOP) or a socket (ENXIO) is not a regular file; else nothing is known
        Err(e) => {
            return match std::fs::symlink_metadata(p) {
                Ok(m) if !m.file_type().is_file() => not_small(),
                _ => Err(e),
            }
        }
    };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() || meta.len() > MAX_FILE {
        return not_small();
    }
    let mut buf = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_FILE {
        return not_small();
    }
    Ok(Some(Ok(buf)))
}

/// One JSON object whose `schema` is 1, every other entry kept as its bytes. The error is log-safe:
/// a category and a position, never a value. A key given twice keeps its last occurrence, as
/// serde_json reads it.
fn decode(bytes: &[u8]) -> Result<StorageSettings, String> {
    let mut entries: Raw = serde_json::from_slice(bytes).map_err(|e| {
        if e.is_data() {
            "not a JSON object".to_string()
        } else {
            format!("not JSON at line {} column {}", e.line(), e.column())
        }
    })?;
    let schema = entries.remove("schema");
    if schema.and_then(|v| serde_json::from_str::<u64>(v.get()).ok()) != Some(SCHEMA) {
        return Err(format!("schema is not {SCHEMA}"));
    }
    Ok(StorageSettings { entries })
}

/// `{"schema":1` first, then every entry in key order, each as its bytes, and a newline.
fn encode(s: &StorageSettings) -> Result<Vec<u8>, serde_json::Error> {
    let mut out = format!("{{\"schema\":{SCHEMA}").into_bytes();
    for (key, value) in &s.entries {
        out.push(b',');
        serde_json::to_writer(&mut out, key)?;
        out.push(b':');
        out.extend_from_slice(value.get().as_bytes());
    }
    out.extend_from_slice(b"}\n");
    Ok(out)
}

/// Move the invalid file aside (never deleted; a symlink is moved itself, never followed).
fn move_aside(state_dir: &Path) -> Result<PathBuf, String> {
    let from = path(state_dir);
    for n in 1..=MOVE_ASIDE_TRIES {
        let to = state_dir.join(format!("{STORAGE_FILE}.invalid-{n}"));
        if std::fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        return match std::fs::rename(&from, &to) {
            Ok(()) => Ok(to),
            Err(e) => Err(format!("cannot move it aside: {e}")),
        };
    }
    Err(format!("no free {STORAGE_FILE}.invalid-<n> name"))
}

/// One line on stderr.
fn say(line: &str) {
    #[cfg(test)]
    tests::record_line(line);
    eprintln!("{line}");
}

/// Read `state/storage.json`: absent ⇒ every default, nothing created; invalid ⇒ every default and
/// the file moved aside, said once on stderr (module doc); a file that cannot be read ⇒
/// [`ReadError`]. Not from inside an [`update`]'s change (one lock).
pub fn load(state_dir: &Path) -> Result<Loaded, ReadError> {
    load_locked(state_dir, &mut file_lock())
}

fn load_locked(state_dir: &Path, stuck: &mut Stuck) -> Result<Loaded, ReadError> {
    let p = path(state_dir);
    let read = match read_file(&p)? {
        None => Ok(StorageSettings::default()),
        Some(bytes) => bytes.and_then(|b| decode(&b)),
    };
    let why = match read {
        Ok(settings) => {
            stuck.remove(&p);
            return Ok(Loaded {
                settings,
                invalid: None,
            });
        }
        Err(why) => why,
    };
    let moved_to = match move_aside(state_dir) {
        Ok(to) => {
            say(&format!(
                "111 storage: {} invalid ({why}); moved to {}; every default holds",
                p.display(),
                to.display()
            ));
            stuck.remove(&p);
            Some(to)
        }
        Err(e) => {
            let line = format!(
                "111 storage: {} invalid ({why}; {e}); every default holds",
                p.display()
            );
            if stuck.get(&p) != Some(&line) {
                say(&line);
                stuck.insert(p, line);
            }
            None
        }
    };
    Ok(Loaded {
        settings: StorageSettings::default(),
        invalid: Some(Invalid { why, moved_to }),
    })
}

/// Read-modify-write under the file's lock: one read ([`load`]), the caller's `change`, and one
/// atomic 0600 write only when a key then reads differently. Returns the settings the file now
/// holds and whether a write happened. A file that cannot be read, or cannot be moved aside, is
/// never written over; a `change` that fails leaves the file untouched.
pub fn update<E>(
    state_dir: &Path,
    change: impl FnOnce(&mut StorageSettings) -> Result<(), E>,
) -> Result<(StorageSettings, bool), UpdateError<E>> {
    let mut stuck = file_lock();
    let Loaded { settings, invalid } =
        load_locked(state_dir, &mut stuck).map_err(UpdateError::Read)?;
    let mut after = settings.clone();
    change(&mut after).map_err(UpdateError::Change)?;
    if after.reading() == settings.reading() {
        return Ok((settings, false));
    }
    if invalid.is_some_and(|i| i.moved_to.is_none()) {
        return Err(UpdateError::NotMovedAside);
    }
    let bytes = encode(&after).map_err(|e| UpdateError::Write(e.to_string()))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(UpdateError::TooLarge);
    }
    crate::util::fs::atomic_write(&path(state_dir), &bytes, 0o600)
        .map_err(|e| UpdateError::Write(format!("{e:#}")))?;
    Ok((after, true))
}

/// Why [`update`] failed. But for [`UpdateError::Write`], the file is as [`load`] leaves it.
#[derive(Debug)]
pub enum UpdateError<E> {
    /// The file could not be read.
    Read(ReadError),
    /// The change refused itself.
    Change(E),
    /// An invalid file could not be moved aside (stderr says why).
    NotMovedAside,
    /// The settings would pass [`MAX_FILE`], which the next read would refuse.
    TooLarge,
    /// The write failed.
    Write(String),
}

impl<E: std::fmt::Display> std::fmt::Display for UpdateError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpdateError::Read(e) => e.fmt(f),
            UpdateError::Change(e) => e.fmt(f),
            UpdateError::NotMovedAside => {
                write!(f, "{STORAGE_FILE} is invalid and cannot be moved aside")
            }
            UpdateError::TooLarge => write!(f, "{STORAGE_FILE} would pass {MAX_FILE} bytes"),
            UpdateError::Write(e) => write!(f, "cannot write {STORAGE_FILE}: {e}"),
        }
    }
}

impl<E: std::fmt::Debug + std::fmt::Display> std::error::Error for UpdateError<E> {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    thread_local! {
        /// The `errno` every open of the file fails with on this test's thread, while set.
        static FAIL_OPEN: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
        /// The lines [`say`] wrote on this test's thread.
        static SAID: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Records a line [`say`] writes (test builds only).
    pub(super) fn record_line(line: &str) {
        SAID.with(|s| s.borrow_mut().push(line.to_string()));
    }

    fn lines_said() -> Vec<String> {
        SAID.with(|s| s.borrow().clone())
    }

    /// The error [`open_file`] fails with (test builds only): root reads any regular file, so no
    /// mode makes one unreadable.
    pub(super) fn injected_open_error() -> Option<std::io::Error> {
        FAIL_OPEN
            .with(|c| c.get())
            .map(std::io::Error::from_raw_os_error)
    }

    type Change = Result<(), SettingsError>;

    fn node(b: u8) -> NodeId {
        NodeId::from([b; 32])
    }

    fn hash(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    fn consent(release: &str, store: StorageStore, h: char) -> UpdateWithoutCopy {
        UpdateWithoutCopy {
            release: release.into(),
            store,
            hash: hash(h),
        }
    }

    fn write_raw(dir: &Path, bytes: impl AsRef<[u8]>) {
        std::fs::write(path(dir), bytes).unwrap();
    }

    fn text(dir: &Path) -> String {
        std::fs::read_to_string(path(dir)).unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// The file as the filesystem holds it: a rewrite, even of the same bytes, changes it.
    fn stamp(dir: &Path) -> (u64, i64, i64, String) {
        let m = std::fs::symlink_metadata(path(dir)).unwrap();
        (m.ino(), m.ctime(), m.ctime_nsec(), text(dir))
    }

    fn assert_defaults(s: &StorageSettings, what: &str) {
        assert_eq!(s.keep_bytes(), None, "{what}");
        assert_eq!(s.keep_default(), None, "{what}: absent until row D10");
        for c in Class::ALL {
            assert_eq!(s.cap(c), None, "{what}: {c:?}");
        }
        assert_eq!(s.log_max_file_bytes(), 4_194_304, "{what}");
        assert!(s.follow().is_empty(), "{what}");
        assert!(s.sources().is_empty(), "{what}");
        assert_eq!(s.max_streams(), 4, "{what}");
        assert!(s.update_without_copy().is_empty(), "{what}");
        for sw in Switch::ALL {
            assert!(!s.stored(sw).unwrap_or_default(), "{what}: {sw:?}");
            assert_eq!(s.read_consent(sw).unwrap_or_default(), None, "{what}");
        }
    }

    /// Every key at a value that is not its default.
    fn set_everything(s: &mut StorageSettings) -> Change {
        s.set_keep_bytes(Some(3 << 30))?;
        s.init_keep_default(2 << 30)?;
        s.set_cap(Class::Agent, Some(400))?;
        s.set_cap(Class::Heal, Some(100))?;
        s.set_log_max_file_bytes(1 << 20)?;
        s.set_follow(&[node(2), node(1), node(2)])?;
        s.set_sources(&BTreeMap::from([(
            node(1),
            vec![
                "https://hub.example.org/origin/v1/".to_string(),
                "http://192.168.1.9:11180/origin/v1".to_string(),
                "https://hub.example.org/origin/v1".to_string(),
            ],
        )]))?;
        for (sw, h) in Switch::ALL.into_iter().zip(['a', 'b', 'c']) {
            s.set_switch(sw, true)?;
            s.record_consent(sw, &hash(h))?;
        }
        s.set_max_streams(16)?;
        s.record_update_without_copy(&consent("2027.1.0", StorageStore::NodeState, 'd'))
    }

    #[test]
    fn an_absent_file_reads_every_default_and_is_not_created() {
        let t = tempfile::tempdir().unwrap();
        let l = load(t.path()).unwrap();
        assert_eq!(l.invalid, None);
        assert_defaults(&l.settings, "absent");
        assert!(names(t.path()).is_empty(), "a read creates nothing");
    }

    #[test]
    fn every_key_round_trips_in_the_contract_s_nesting_at_0600() {
        let t = tempfile::tempdir().unwrap();
        // a looser file and umask do not carry over
        write_raw(t.path(), r#"{"schema":1}"#);
        std::fs::set_permissions(path(t.path()), std::fs::Permissions::from_mode(0o644)).unwrap();
        let ino = std::fs::metadata(path(t.path())).unwrap().ino();
        let (_, changed) = update(t.path(), set_everything).unwrap();
        assert!(changed);
        let m = std::fs::symlink_metadata(path(t.path())).unwrap();
        assert_eq!(m.permissions().mode() & 0o7777, 0o600);
        assert_ne!(m.ino(), ino, "a temp file and a rename, never in place");
        assert_eq!(names(t.path()), [STORAGE_FILE], "no temp file left");
        assert_eq!(
            serde_json::from_str::<Value>(&text(t.path())).unwrap(),
            json!({
                "schema": 1,
                "keep_bytes": 3221225472u64,
                "keep_default": 2147483648u64,
                "caps": {"agent": 400, "heal": 100},
                "logs": {"max_file_bytes": 1048576},
                "follow": [hex(&node(2)), hex(&node(1))],
                "sources": {hex(&node(1)): [
                    "https://hub.example.org/origin/v1",
                    "http://192.168.1.9:11180/origin/v1"
                ]},
                "origin": {"datasets": true, "components": true, "termux": true, "max_streams": 16},
                "consents": {
                    "datasets_serve": hash('a'),
                    "components_serve": hash('b'),
                    "components_serve_termux": hash('c')
                },
                "update_without_copy": [
                    {"release": "2027.1.0", "store": "node_state", "hash": hash('d')}
                ]
            })
        );
        let s = load(t.path()).unwrap().settings;
        assert_eq!(s.keep_bytes(), Some(3 << 30));
        assert_eq!(s.keep_default(), Some(2 << 30));
        assert_eq!(Class::ALL.map(|c| s.cap(c)), [Some(400), Some(100)]);
        assert_eq!(s.log_max_file_bytes(), 1 << 20);
        assert_eq!(s.follow(), [node(2), node(1)]);
        assert_eq!(s.sources()[&node(1)].len(), 2, "one spelling per URL");
        assert_eq!(s.max_streams(), 16);
        assert_eq!(
            s.update_without_copy(),
            [consent("2027.1.0", StorageStore::NodeState, 'd')]
        );
    }

    #[test]
    fn only_a_key_that_was_set_is_written() {
        let t = tempfile::tempdir().unwrap();
        let (_, changed) = update(t.path(), |s| s.init_keep_default(2 << 30)).unwrap();
        assert!(changed);
        assert_eq!(
            text(t.path()),
            "{\"schema\":1,\"keep_default\":2147483648}\n"
        );
        // an install-time fact: the next start's figure does not replace it
        let before = stamp(t.path());
        let (s, changed) = update(t.path(), |s| s.init_keep_default(7)).unwrap();
        assert!(!changed);
        assert_eq!(s.keep_default(), Some(2 << 30));
        assert_eq!(stamp(t.path()), before);
    }

    #[test]
    fn a_keep_default_this_release_cannot_read_is_never_replaced() {
        for held in [
            "2147483648.0",
            "9007199254740992",
            "-1",
            "\"2 GiB\"",
            "{\"bytes\": 2147483648}",
        ] {
            let t = tempfile::tempdir().unwrap();
            write_raw(
                t.path(),
                format!("{{\"schema\":1,\"keep_default\":{held}}}"),
            );
            let before = stamp(t.path());
            let (s, changed) = update(t.path(), |s| s.init_keep_default(7)).unwrap();
            assert!(!changed, "{held}");
            assert_eq!(s.keep_default(), None, "{held}: no figure to run with");
            assert_eq!(stamp(t.path()), before, "{held}");
            // beside another key's change too
            update(t.path(), |s| -> Change {
                s.init_keep_default(7)?;
                s.set_max_streams(2)
            })
            .unwrap();
            assert_eq!(
                text(t.path()),
                format!(
                    "{{\"schema\":1,\"keep_default\":{held},\"origin\":{{\"max_streams\":2}}}}\n"
                )
            );
        }
        // `null` is no figure
        let t = tempfile::tempdir().unwrap();
        write_raw(t.path(), r#"{"schema":1,"keep_default":null}"#);
        let (s, changed) = update(t.path(), |s| s.init_keep_default(7)).unwrap();
        assert!(changed);
        assert_eq!(s.keep_default(), Some(7));
    }

    #[test]
    fn nothing_is_written_without_a_change() {
        // absent: every default set, every consent and entry forgotten
        let t = tempfile::tempdir().unwrap();
        let (_, changed) = update(t.path(), |s| -> Change {
            s.set_keep_bytes(None)?;
            s.set_cap(Class::Agent, None)?;
            s.set_cap(Class::Heal, None)?;
            s.set_log_max_file_bytes(DEFAULT_LOG_MAX_FILE_BYTES)?;
            s.set_follow(&[])?;
            s.set_sources(&BTreeMap::from([(node(1), Vec::new())]))?;
            for sw in Switch::ALL {
                s.set_switch(sw, false)?;
            }
            s.set_max_streams(DEFAULT_MAX_STREAMS)?;
            s.forget_update_without_copy("2027.1.0")
        })
        .unwrap();
        assert!(!changed);
        assert!(names(t.path()).is_empty(), "no file, no temp file");

        // present: the same values again, and a value set and set back
        update(t.path(), set_everything).unwrap();
        let before = stamp(t.path());
        let (_, changed) = update(t.path(), set_everything).unwrap();
        assert!(!changed);
        let (_, changed) = update(t.path(), |s| -> Change {
            s.set_max_streams(2)?;
            s.set_max_streams(16)?;
            s.set_cap(Class::Heal, None)?;
            s.set_cap(Class::Heal, Some(100))
        })
        .unwrap();
        assert!(!changed);
        // a change that refuses itself after a set
        let e = update(t.path(), |s| {
            s.set_max_streams(2)?;
            s.set_max_streams(0)
        })
        .unwrap_err();
        assert!(matches!(e, UpdateError::Change(_)), "{e}");
        assert_eq!(stamp(t.path()), before);
        assert_eq!(names(t.path()), [STORAGE_FILE]);
    }

    #[test]
    fn an_invalid_file_is_moved_aside_and_every_default_holds() {
        let on = r#""origin":{"datasets":true},"follow":["SENTINEL"]"#;
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("not JSON", b"keep_bytes=SENTINEL".to_vec()),
            ("truncated", format!("{{\"schema\":1,{on}").into_bytes()),
            (
                "two documents",
                format!("{{\"schema\":1}}{{{on}}}").into_bytes(),
            ),
            ("an array", b"[\"SENTINEL\"]".to_vec()),
            ("null", b"null".to_vec()),
            ("no schema", format!("{{{on}}}").into_bytes()),
            (
                "another schema",
                format!("{{\"schema\":2,{on}}}").into_bytes(),
            ),
            (
                "not UTF-8",
                b"{\"schema\":1,\"SENTINEL\":\"\xff\"}".to_vec(),
            ),
            (
                "over the size cap",
                format!("{{\"schema\":1,{on}}}{}", " ".repeat(MAX_FILE as usize)).into_bytes(),
            ),
        ];
        for (what, bytes) in cases {
            let t = tempfile::tempdir().unwrap();
            write_raw(t.path(), &bytes);
            let l = load(t.path()).unwrap();
            assert_defaults(&l.settings, what);
            let invalid = l.invalid.unwrap_or_else(|| panic!("{what}: read as valid"));
            assert!(!invalid.why.contains("SENTINEL"), "{what}: {}", invalid.why);
            let aside = t.path().join("storage.json.invalid-1");
            assert_eq!(invalid.moved_to.as_deref(), Some(&*aside), "{what}");
            assert_eq!(std::fs::read(&aside).unwrap(), bytes, "{what}: kept");
            assert_eq!(names(t.path()), ["storage.json.invalid-1"], "{what}");
            // the next one takes the next free name, and a change starts from the defaults
            write_raw(t.path(), &bytes);
            let (_, changed) = update(t.path(), |s| s.set_max_streams(2)).unwrap();
            assert!(changed, "{what}");
            assert_eq!(
                std::fs::read(t.path().join("storage.json.invalid-2")).unwrap(),
                bytes,
                "{what}"
            );
            assert_eq!(
                text(t.path()),
                "{\"schema\":1,\"origin\":{\"max_streams\":2}}\n",
                "{what}"
            );
        }
    }

    #[test]
    fn what_is_not_a_regular_file_is_moved_itself_and_never_followed() {
        use std::os::unix::fs::FileTypeExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let target = d.join("elsewhere");
        std::fs::write(&target, r#"{"schema":1,"origin":{"max_streams":9}}"#).unwrap();
        std::os::unix::fs::symlink(&target, path(d)).unwrap();
        let l = load(d).unwrap();
        assert_defaults(&l.settings, "symlink");
        let kind = |n: u32| {
            std::fs::symlink_metadata(d.join(format!("storage.json.invalid-{n}")))
                .unwrap()
                .file_type()
        };
        assert!(kind(1).is_symlink());
        assert!(target.exists(), "the target is never touched");

        std::fs::create_dir(path(d)).unwrap();
        assert!(load(d).unwrap().invalid.is_some());
        assert!(kind(2).is_dir());

        // a FIFO: the read never waits on it
        let fifo = std::ffi::CString::new(path(d).into_os_string().into_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo reads it only.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(load(d).unwrap().invalid.is_some());
        assert!(kind(3).is_fifo());

        let _socket = std::os::unix::net::UnixListener::bind(path(d)).unwrap();
        assert!(load(d).unwrap().invalid.is_some());
        assert!(kind(4).is_socket());
    }

    #[test]
    fn an_unknown_key_is_kept_byte_for_byte_across_a_write() {
        // a later release's keys, at the top and inside this release's groups, with values a
        // `serde_json::Value` would round, reformat or refuse
        let t = tempfile::tempdir().unwrap();
        write_raw(
            t.path(),
            concat!(
                "{ \"zz.later\" : 1E400, \"schema\": 1,\n",
                " \"caps\": {\"datasets\": 18446744073709551616, \"agent\": 5},\n",
                " \"consents\": {\"later_serve\": {\"text\": 2, \"at\": -0}},\n",
                " \"origin\": {\"later\": [1,  2], \"max_streams\": 8},\n",
                " \"later\": {\"b\": 0.10, \"a\": \"caf\\u00e9\"} }\n"
            ),
        );
        let l = load(t.path()).unwrap();
        assert_eq!(l.invalid, None, "an unknown key is never invalid");
        assert_eq!(l.settings.cap(Class::Agent), Some(5));
        assert_eq!(l.settings.max_streams(), 8);

        update(t.path(), |s| -> Change {
            s.set_cap(Class::Agent, None)?;
            s.set_max_streams(2)?;
            s.record_consent(Switch::Datasets, &hash('a'))
        })
        .unwrap();
        assert_eq!(
            text(t.path()),
            format!(
                concat!(
                    "{{\"schema\":1,\"caps\":{{\"datasets\":18446744073709551616}},",
                    "\"consents\":{{\"datasets_serve\":\"{}\",",
                    "\"later_serve\":{{\"text\": 2, \"at\": -0}}}},",
                    "\"later\":{{\"b\": 0.10, \"a\": \"caf\\u00e9\"}},",
                    "\"origin\":{{\"later\":[1,  2],\"max_streams\":2}},",
                    "\"zz.later\":1E400}}\n"
                ),
                hash('a')
            )
        );
        // and turning a switch off forgets that switch's consent only
        update(t.path(), |s| s.set_switch(Switch::Datasets, false)).unwrap();
        assert!(text(t.path()).contains("\"consents\":{\"later_serve\":{\"text\": 2, \"at\": -0}}"));
    }

    #[test]
    fn a_value_this_release_cannot_read_reads_the_default_and_stays_until_its_key_is_set() {
        let later = json!({
            "schema": 1,
            "keep_bytes": "auto",
            "keep_default": 1.5,
            "caps": {"agent": -1, "heal": MAX_BYTES + 1},
            "logs": {"max_file_bytes": 0},
            "follow": [hex(&node(1)), "node1later"],
            "sources": {hex(&node(1)): ["ipfs://later"]},
            "origin": {"datasets": "lan", "components": 1, "termux": null, "max_streams": 17},
            "consents": {
                "datasets_serve": hash('A'),
                "components_serve": "ab",
                "components_serve_termux": 3
            },
            "update_without_copy": {"later": true}
        });
        let t = tempfile::tempdir().unwrap();
        write_raw(t.path(), later.to_string());
        let l = load(t.path()).unwrap();
        assert_eq!(l.invalid, None);
        assert_defaults(&l.settings, "a later release's values");

        // another key's change keeps every one of them
        let mut want = later.clone();
        want["origin"]["max_streams"] = json!(5);
        update(t.path(), |s| s.set_max_streams(5)).unwrap();
        let held = || serde_json::from_str::<Value>(&text(t.path())).unwrap();
        assert_eq!(held(), want);

        // a set replaces it, even by the default it read as: a switch turned off here stays off
        // after an update back to the release that wrote it
        let (_, changed) = update(t.path(), |s| -> Change {
            s.set_switch(Switch::Datasets, false)?;
            s.set_keep_bytes(None)?;
            s.set_follow(&[])
        })
        .unwrap();
        assert!(changed);
        let now = held();
        assert_eq!(now["origin"]["datasets"], json!(false));
        assert_eq!(now["consents"].get("datasets_serve"), None);
        assert_eq!(now.get("keep_bytes"), None);
        assert_eq!(now["follow"], json!([]));
        assert_eq!(now["origin"]["components"], json!(1), "not set: kept");
        // the tick under it goes off with it, whatever a later release stored there
        update(t.path(), |s| s.set_switch(Switch::Components, false)).unwrap();
        let now = held();
        assert_eq!(
            now["origin"],
            json!({"datasets": false, "components": false, "termux": false, "max_streams": 5})
        );
        assert_eq!(now.get("consents"), None);

        // a group that is not an object
        write_raw(t.path(), r#"{"schema":1,"caps":7,"origin":null}"#);
        assert_defaults(&load(t.path()).unwrap().settings, "groups");
        update(t.path(), |s| s.set_cap(Class::Heal, Some(9))).unwrap();
        assert_eq!(
            text(t.path()),
            "{\"schema\":1,\"caps\":{\"heal\":9},\"origin\":null}\n"
        );
    }

    #[test]
    fn a_switch_serves_only_under_the_consent_owed_now() {
        let (a, b, c) = (hash('a'), hash('b'), hash('c'));
        let owed = Owed {
            datasets: Some(&a),
            components: Some(&b),
            termux: Some(&c),
        };
        let on = |s: &StorageSettings, o: &Owed<'_>| Switch::ALL.map(|sw| s.serves(sw, o));

        // edited by hand: every switch on, no consent
        let t = tempfile::tempdir().unwrap();
        write_raw(
            t.path(),
            r#"{"schema":1,"origin":{"datasets":true,"components":true,"termux":true}}"#,
        );
        let mut s = load(t.path()).unwrap().settings;
        assert_eq!(on(&s, &owed), [false; 3]);
        for (sw, h) in Switch::ALL.into_iter().zip([&a, &b, &c]) {
            s.record_consent(sw, h).unwrap();
        }
        assert_eq!(on(&s, &owed), [true; 3]);
        // a changed text, or a switch no longer offered
        let changed = Owed {
            datasets: Some(&b),
            ..owed
        };
        assert_eq!(on(&s, &changed), [false, true, true]);
        assert_eq!(on(&s, &Owed::default()), [false; 3]);
        // the Termux tick is one under `origin.components`
        s.set_switch(Switch::Components, false).unwrap();
        assert_eq!(on(&s, &owed), [true, false, false]);
        // off forgot the consent: on again asks again
        s.set_switch(Switch::Components, true).unwrap();
        assert!(!s.consented(Switch::Components, &b));
        assert_eq!(on(&s, &owed), [true, false, false]);
        // the plain text accepted again does not bring the Termux files back: the tick went off
        // with its switch, and its own text is asked again
        s.record_consent(Switch::Components, &b).unwrap();
        assert_eq!(on(&s, &owed), [true, true, false]);
        assert_eq!(s.stored(Switch::Termux), Ok(false));
        assert!(!s.consented(Switch::Termux, &c));
        s.set_switch(Switch::Termux, true).unwrap();
        assert_eq!(on(&s, &owed), [true, true, false]);
        s.record_consent(Switch::Termux, &c).unwrap();
        assert_eq!(on(&s, &owed), [true; 3]);
        // the tick alone leaves its switch on
        s.set_switch(Switch::Termux, false).unwrap();
        assert_eq!(on(&s, &owed), [true, true, false]);
        assert_eq!(
            s.record_consent(Switch::Components, &hash('B')),
            Err(refuse("consents.components_serve"))
        );
    }

    #[test]
    fn a_consent_without_a_copy_is_kept_per_release_and_store() {
        use StorageStore::{Fabric, NodeState};
        // an element of a store this release does not know, and one with a later member
        let later = format!(
            "{{\"release\": \"2027.1.0\", \"store\": \"datasets\", \"hash\": \"{}\"}}",
            hash('e')
        );
        let known = format!(
            "{{\"release\": \"2027.1.0\", \"store\": \"fabric\", \"hash\": \"{}\", \"at\": 7}}",
            hash('a')
        );
        let t = tempfile::tempdir().unwrap();
        write_raw(
            t.path(),
            format!("{{\"schema\":1,\"update_without_copy\":[{later}, {known}]}}"),
        );
        let read = || load(t.path()).unwrap().settings.update_without_copy();
        assert_eq!(read(), [consent("2027.1.0", Fabric, 'a')]);

        let before = stamp(t.path());
        let again = consent("2027.1.0", Fabric, 'a');
        let (_, changed) = update(t.path(), |s| s.record_update_without_copy(&again)).unwrap();
        assert!(!changed);
        assert_eq!(stamp(t.path()), before);

        for c in [
            consent("2027.1.0", NodeState, 'b'),
            consent("2027.2.0", Fabric, 'c'),
            consent("2027.1.0", Fabric, 'd'),
        ] {
            update(t.path(), |s| s.record_update_without_copy(&c)).unwrap();
        }
        assert_eq!(
            read(),
            [
                consent("2027.1.0", NodeState, 'b'),
                consent("2027.2.0", Fabric, 'c'),
                consent("2027.1.0", Fabric, 'd'),
            ],
            "the new text's hash replaced the old one"
        );
        assert!(text(t.path()).contains(&later), "kept byte for byte");

        // confirmed or reverted: that release's entries go, whatever their store
        update(t.path(), |s| s.forget_update_without_copy("2027.1.0")).unwrap();
        assert_eq!(read(), [consent("2027.2.0", Fabric, 'c')]);
        assert!(!text(t.path()).contains("datasets"));
        update(t.path(), |s| s.forget_update_without_copy("2027.2.0")).unwrap();
        assert_eq!(text(t.path()), "{\"schema\":1}\n");

        // bounded, the oldest first out; a malformed one refused
        let mut s = StorageSettings::default();
        for n in 0..=MAX_UPDATE_WITHOUT_COPY {
            s.record_update_without_copy(&consent(&format!("r{n}"), Fabric, 'a'))
                .unwrap();
        }
        let held = s.update_without_copy();
        assert_eq!(held.len(), MAX_UPDATE_WITHOUT_COPY);
        assert_eq!(held[0].release, "r1");
        for bad in [
            consent("", Fabric, 'a'),
            consent(&"r".repeat(MAX_RELEASE + 1), Fabric, 'a'),
            consent("2027.1.0\n", Fabric, 'a'),
            consent("2027.1.0", Fabric, 'A'),
        ] {
            assert_eq!(
                s.record_update_without_copy(&bad),
                Err(refuse(UPDATE_WITHOUT_COPY)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn values_outside_their_range_are_refused() {
        let mut s = StorageSettings::default();
        for n in [0, MAX_BYTES] {
            s.set_keep_bytes(Some(n)).unwrap();
            assert_eq!(s.keep_bytes(), Some(n));
        }
        assert_eq!(
            s.set_keep_bytes(Some(MAX_BYTES + 1)),
            Err(refuse(KEEP_BYTES))
        );
        assert_eq!(
            s.set_cap(Class::Agent, Some(u64::MAX)),
            Err(refuse(CAPS_AGENT))
        );
        for n in [0, MAX_BYTES + 1] {
            assert_eq!(s.set_log_max_file_bytes(n), Err(refuse(LOG_MAX_FILE_BYTES)));
        }
        for n in [0, MAX_STREAMS + 1] {
            assert_eq!(s.set_max_streams(n), Err(refuse(ORIGIN_MAX_STREAMS)));
        }
        let many: Vec<NodeId> = (0..=MAX_PUBLISHERS as u8).map(node).collect();
        s.set_follow(&many[1..]).unwrap();
        assert_eq!(s.follow().len(), MAX_PUBLISHERS);
        assert_eq!(s.set_follow(&many), Err(refuse(FOLLOW)));
        assert_eq!(
            s.follow().len(),
            MAX_PUBLISHERS,
            "a refusal changes nothing"
        );
    }

    #[test]
    fn sources_are_http_urls_without_credentials() {
        let mut s = StorageSettings::default();
        let one = |url: &str| BTreeMap::from([(node(1), vec![url.to_string()])]);
        for (url, held) in [
            ("https://a.example", "https://a.example"),
            ("https://a.example:8443/x/", "https://a.example:8443/x"),
            ("http://a.example/", "http://a.example"),
            (
                "http://[fd00::1]:11180/origin/v1/",
                "http://[fd00::1]:11180/origin/v1",
            ),
        ] {
            s.set_sources(&one(url)).unwrap();
            assert_eq!(s.sources(), one(held), "{url}");
        }
        let long = format!("https://a.example/{}", "x".repeat(MAX_SOURCE_URL));
        for bad in [
            "",
            "a.example",
            "/srv/origin",
            "file:///srv/origin",
            "ftp://a.example",
            "https://",
            "https://user:pw@a.example",
            "https://a.example/?q",
            "https://a.example/#f",
            "https://a.example/a b",
            "https://a.example/\r\nX: 1",
            "https://\u{e9}.example",
            &long,
        ] {
            assert_eq!(s.set_sources(&one(bad)), Err(refuse(SOURCES)), "{bad:?}");
        }
        let urls = |n: usize| (0..n).map(|i| format!("https://h{i}.example")).collect();
        s.set_sources(&BTreeMap::from([(node(1), urls(MAX_SOURCE_URLS))]))
            .unwrap();
        assert_eq!(
            s.set_sources(&BTreeMap::from([(node(1), urls(MAX_SOURCE_URLS + 1))])),
            Err(refuse(SOURCES))
        );
        let publishers = (0..=MAX_PUBLISHERS as u8)
            .map(|b| (node(b), urls(1)))
            .collect();
        assert_eq!(s.set_sources(&publishers), Err(refuse(SOURCES)));
    }

    #[test]
    fn settings_the_next_read_would_refuse_are_never_written() {
        let t = tempfile::tempdir().unwrap();
        update(t.path(), set_everything).unwrap();
        let before = stamp(t.path());
        let url = |i: usize| format!("https://h{i}.example/{}", "x".repeat(400));
        let big: BTreeMap<_, _> = (0..MAX_PUBLISHERS as u8)
            .map(|b| (node(b), (0..MAX_SOURCE_URLS).map(url).collect()))
            .collect();
        let e = update(t.path(), |s| s.set_sources(&big)).unwrap_err();
        assert!(matches!(e, UpdateError::TooLarge), "{e}");
        assert_eq!(stamp(t.path()), before);
        assert_eq!(names(t.path()), [STORAGE_FILE]);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_never_moved_or_replaced() {
        let t = tempfile::tempdir().unwrap();
        update(t.path(), set_everything).unwrap();
        let before = stamp(t.path());
        for errno in [libc::EMFILE, libc::EACCES, libc::EIO, libc::EINTR] {
            FAIL_OPEN.with(|c| c.set(Some(errno)));
            assert!(load(t.path()).is_err(), "errno {errno}");
            let e = update(t.path(), |s| s.set_max_streams(1)).unwrap_err();
            assert!(matches!(e, UpdateError::Read(_)), "errno {errno}: {e}");
            assert_eq!(stamp(t.path()), before, "errno {errno}");
            assert_eq!(names(t.path()), [STORAGE_FILE], "errno {errno}");
        }
        FAIL_OPEN.with(|c| c.set(None));
        assert_eq!(load(t.path()).unwrap().settings.max_streams(), 16);
    }

    #[test]
    fn an_invalid_file_that_cannot_be_moved_aside_is_never_written_over() {
        let t = tempfile::tempdir().unwrap();
        for n in 1..=MOVE_ASIDE_TRIES {
            std::fs::write(t.path().join(format!("{STORAGE_FILE}.invalid-{n}")), "").unwrap();
        }
        let later = r#"{"schema":2,"consents":{"datasets_serve":"later"}}"#;
        write_raw(t.path(), later);
        let l = load(t.path()).unwrap();
        assert_defaults(&l.settings, "not moved");
        assert_eq!(l.invalid.unwrap().moved_to, None);
        let e = update(t.path(), |s| s.set_max_streams(1)).unwrap_err();
        assert!(matches!(e, UpdateError::NotMovedAside), "{e}");
        assert_eq!(text(t.path()), later);

        // said once while it stays, however often it is read
        let said = |n: usize, what: &str| {
            let lines = lines_said();
            assert_eq!(lines.len(), n, "{what}: {lines:?}");
        };
        for _ in 0..3 {
            assert!(load(t.path()).unwrap().invalid.is_some());
        }
        said(1, "one stuck file");
        // another defect is news, once
        write_raw(t.path(), "not JSON");
        load(t.path()).unwrap();
        load(t.path()).unwrap();
        said(2, "another defect");
        // and so is the same one after a good file
        write_raw(t.path(), r#"{"schema":1}"#);
        assert_eq!(load(t.path()).unwrap().invalid, None);
        write_raw(t.path(), "not JSON");
        load(t.path()).unwrap();
        said(3, "after a good file");
        std::fs::remove_file(path(t.path())).unwrap();
        assert_eq!(load(t.path()).unwrap().invalid, None);
        write_raw(t.path(), "not JSON");
        load(t.path()).unwrap();
        said(4, "after no file");
        // each move is said, and moving it ends the silence
        for n in [5, 6] {
            std::fs::remove_file(t.path().join(format!("{STORAGE_FILE}.invalid-7"))).unwrap();
            write_raw(t.path(), "not JSON");
            assert!(load(t.path()).unwrap().invalid.unwrap().moved_to.is_some());
            said(n, "moved");
        }
        write_raw(t.path(), "not JSON");
        load(t.path()).unwrap();
        said(7, "stuck again after a move");
    }

    #[test]
    fn a_read_never_moves_aside_the_file_a_writer_just_put_there() {
        for _ in 0..40 {
            let t = tempfile::tempdir().unwrap();
            write_raw(t.path(), "not JSON");
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| load(t.path()).unwrap());
                }
                s.spawn(|| update(t.path(), |s| s.set_max_streams(2)).unwrap());
            });
            assert_eq!(names(t.path()), [STORAGE_FILE, "storage.json.invalid-1"]);
            assert_eq!(load(t.path()).unwrap().settings.max_streams(), 2);
        }
    }

    #[test]
    fn debug_shows_names_only() {
        let t = tempfile::tempdir().unwrap();
        write_raw(
            t.path(),
            r#"{"schema":1,"sources":{"x":["https://user:SENTINEL@h"]}}"#,
        );
        let l = load(t.path()).unwrap();
        let shown = format!("{l:?}");
        assert!(
            shown.contains("sources") && !shown.contains("SENTINEL"),
            "{shown}"
        );
    }
}
