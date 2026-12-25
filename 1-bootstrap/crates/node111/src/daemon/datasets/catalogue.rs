//! Layer 8 row D24 (`os/8-storage/README.md` §5.3, §5.4, §6.1 to §6.3; §17 "Path tricks", "A replayed
//! old catalogue"): one publisher's catalogue, from foreign bytes to the one this node keeps.
//!
//! **Foreign until it verifies.** [`Catalogue::offered`] asks in this order: is the publisher the
//! home hub or followed ([`Trust`]); is the file within 1 MiB; is the signature the publisher's own,
//! over these exact bytes ([`signed_input`]); has it at most 1,000 entries, and no more marks and no
//! deeper ones than those need ([`MAX_MARKS`], [`MAX_NESTING`]); only then is it read as TOML. A
//! [`Catalogue`] exists only after all of it, and carries the bytes and the signature as they came: a
//! mirror passes on both, never its own.
//!
//! **What refuses the file, what skips an entry** (§5.4). The file: a `schema` other than 1, another
//! `publisher` than the one asked for, a key the format does not name (in the file or in an entry of
//! a known `kind`), an `id` or a `version` off its pattern, one (`id`, `version`) twice. An entry of
//! an unknown `kind` is passed over whole and counted ([`Catalogue::skipped`], the contract's
//! `Publisher.skipped`). An entry of a known `kind` with any other field missing, mistyped or out of
//! its bounds ([`Entry::bounds`]), or whose `kind` is missing or no string (no newer 111 reads it
//! either), is passed over and counted apart ([`Catalogue::refused`]): the others stay listed.
//!
//! **Freeze** (§6.3). [`Catalogues`] keeps the highest verified `seq` per publisher and refuses a
//! lower one, and the same `seq` over other bytes. The counter is the publisher's (L2 §8.4); no clock
//! is read and nothing expires. A publisher is its key: a new key is another publisher, trusted only
//! once it is followed, and it cannot replace what the old one signed.
//!
//! **The pair on disk**, `state/origin/catalogue/<hex>.toml` and `.toml.sig`, is written beside its
//! names (`.new`), synced, then renamed. Two renames can be cut in two, so [`Catalogues::held`] takes
//! the newest pair that verifies among the two files and their `.new`: after a crash or an error at
//! any step that is the old catalogue or the new one, whole, and the next [`Catalogues::keep`]
//! finishes the renames. Files that verify in no pairing hold nothing, and the next verified catalogue
//! replaces them; a file that cannot be read is an error, and nothing is concluded or written.
//! `<hex>.source` beside them says where the pair was first seen ([`Listed::source`]), written once
//! for a catalogue and bound to it by its `seq`.
//!
//! **Never adds** (§1 rule 2): a parse before the size check, a clock, a timer, a write when a
//! catalogue is read, or offered again. No error quotes a catalogue.

use super::sidecar::Blocks;
use crate::daemon::components::manifest::is_component_id;
use crate::daemon::fabric::json::{hex, parse_node_id};
use crate::daemon::heal::text::misleads;
use crate::daemon::origin::{dir as origin_dir, is_sha256_hex};
use crate::daemon::storage::settings::MAX_SOURCE_URL;
use crate::util::fs::{atomic_write, fsync_dir, read_regular};
use id111::keyset::{verify_strict_tagged, NodeId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::ErrorKind;
use std::ops::Range;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use toml::{Table, Value};

/// The tag the signed input starts with (§6.1).
pub const SIGN_TAG: &[u8] = b"111/catalogue/v1";
/// The largest catalogue any node reads (§5.4; default).
pub const CATALOGUE_MAX_BYTES: usize = 1024 * 1024;
/// The length of a detached signature (§6.1).
pub const SIGNATURE_BYTES: usize = 64;
/// The most entries one catalogue holds (§5.4; default).
pub const MAX_ENTRIES: usize = 1_000;
/// The most brackets, commas, dots and equals signs a catalogue holds outside its strings: 40 an
/// entry, where §5.3's fields take 25. Each may cost the TOML reader about 1 KB, so 1 MiB of dotted
/// keys would cost it 450 MB (measured, 2026-12-24).
pub const MAX_MARKS: usize = 40 * MAX_ENTRIES;
/// How deep a catalogue's brackets nest, and the most dots of one key, where §5.3 takes 3 and none.
/// The TOML reader bounds each at 80 but not their product, and recurses once a level: 640 bytes of
/// dotted keys in inline tables (316 levels) overflow a thread's 2 MiB stack in a debug build
/// (measured, 2026-12-25), and that ends the daemon.
pub const MAX_NESTING: usize = 8;
/// `state/origin/catalogue/` (§5.1).
pub const CATALOGUE_DIR: &str = "catalogue";
/// The `schema` this release reads.
const SCHEMA: i64 = 1;
/// The suffix of a file of the pair before its rename.
const STAGED: &str = ".new";
/// What `util::fs::atomic_write` puts in the name of a file it has not renamed yet.
const TMP_MARK: &str = ".tmp-";

/// Why a catalogue was refused, or could not be read or kept. Log-safe: no byte of the catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogueError {
    /// Neither the home hub nor followed (`untrusted_publisher`, §6.2).
    UntrustedPublisher,
    /// Over [`CATALOGUE_MAX_BYTES`].
    TooLarge(usize),
    /// Not the publisher's signature over these bytes.
    BadSignature,
    /// More than [`MAX_ENTRIES`] entries.
    TooManyEntries,
    /// More than [`MAX_MARKS`] marks.
    TooManyMarks,
    /// Nested deeper than [`MAX_NESTING`].
    TooDeep,
    /// Not TOML, from this line on.
    NotToml { line: usize },
    /// Of another `schema` than this release reads.
    Schema,
    /// `publisher` names another node than the one asked for.
    Publisher,
    /// The file holds a key the format does not name, or lacks or mistypes one it does.
    Keys,
    /// Entry `n` (from 1), of a known `kind`, holds a key the format does not name.
    UnknownKey(usize),
    /// Entry `n`'s `id` is not one.
    Id(usize),
    /// Entry `n`'s `version` is not one.
    Version(usize),
    /// Entry `n` repeats an earlier one's `id` and `version`.
    Repeated(usize),
    /// Older than the one held (§6.3).
    Older { held: u64, offered: u64 },
    /// The `seq` of the one held, over other bytes.
    SameSeq(u64),
    /// The source is no plain http(s) URL (one with a user name or a password among them).
    Source,
    /// The catalogue's files could not be read or written.
    Io(String),
}

impl fmt::Display for CatalogueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use CatalogueError as E;
        match self {
            E::UntrustedPublisher => {
                f.write_str("the publisher is neither this node's home hub nor followed")
            }
            E::TooLarge(n) => {
                write!(
                    f,
                    "the catalogue is {n} bytes, over the limit of {CATALOGUE_MAX_BYTES}"
                )
            }
            E::BadSignature => f.write_str("the catalogue is not signed by its publisher"),
            E::TooManyEntries => {
                write!(f, "the catalogue holds more than {MAX_ENTRIES} entries")
            }
            E::TooManyMarks => f.write_str("the catalogue holds more keys and values than any may"),
            E::TooDeep => f.write_str("the catalogue nests deeper than any may"),
            E::NotToml { line } => write!(f, "the catalogue is not TOML at line {line}"),
            E::Schema => f.write_str("the catalogue has a schema this release does not read"),
            E::Publisher => f.write_str("the catalogue names another publisher"),
            E::Keys => {
                f.write_str("the catalogue's own keys are not schema, publisher, seq, entry")
            }
            E::UnknownKey(n) => write!(f, "entry {n} holds a key this release does not know"),
            E::Id(n) => write!(f, "entry {n} has no valid id"),
            E::Version(n) => write!(f, "entry {n} has no valid version"),
            E::Repeated(n) => write!(f, "entry {n} repeats the id and version of an earlier one"),
            E::Older { held, offered } => write!(
                f,
                "the catalogue is older (seq {offered}) than the one held (seq {held})"
            ),
            E::SameSeq(n) => write!(f, "another catalogue of the same seq {n} is held"),
            E::Source => f.write_str("the source is not a plain http or https URL"),
            E::Io(why) => write!(f, "catalogue files: {why}"),
        }
    }
}

impl std::error::Error for CatalogueError {}

// ---------------------------------------------------------------- the entry

/// `id` (§5.3): `^[a-z0-9][a-z0-9_.-]{0,63}$`.
pub fn is_id(s: &str) -> bool {
    is_name(
        s,
        64,
        |c| c.is_ascii_lowercase() || c.is_ascii_digit(),
        b"_.-",
    )
}

/// `version` (§5.3): `^[A-Za-z0-9][A-Za-z0-9_.+-]{0,39}$`.
pub fn is_version(s: &str) -> bool {
    is_name(s, 40, |c| c.is_ascii_alphanumeric(), b"_.+-")
}

fn is_name(s: &str, max: usize, first: impl Fn(&u8) -> bool, more: &[u8]) -> bool {
    let b = s.as_bytes();
    b.len() <= max
        && b.first().is_some_and(&first)
        && b.iter().all(|c| first(c) || more.contains(c))
}

/// The readers this release knows (§5.3; `patch` is reserved).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Zim,
    Pmtiles,
}

/// What on this node reads a dataset (§5.3, §15.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsedBy {
    Map,
    Encyclopedia,
    Agent,
    Updates,
}

/// One dataset of a catalogue, every field of §5.3 (its table says what each means). The strings but
/// `id` and `version` are the publisher's: untrusted, text only. Serialised as the catalogue holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub version: String,
    pub seq: u64,
    pub size: u64,
    pub sha256: String,
    pub blake3: String,
    pub ob_log: u8,
    pub outboard_sha256: String,
    pub licence: String,
    pub attribution: String,
    pub source_url: String,
    pub built: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fits: Option<String>,
    pub used_by: Vec<UsedBy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book: Option<String>,
}

/// [`Entry`]'s fields: told apart from the keys no release wrote before any value is read, so a
/// mistyped field never hides an unknown key.
const FIELDS: [&str; 18] = [
    "id",
    "kind",
    "name",
    "version",
    "seq",
    "size",
    "sha256",
    "blake3",
    "ob_log",
    "outboard_sha256",
    "licence",
    "attribution",
    "source_url",
    "built",
    "requires",
    "fits",
    "used_by",
    "book",
];

impl Entry {
    /// Every field within §5.3's bounds and the contract's (`DatasetEntry`): `Err` names the first
    /// that is not. A string a person reads holds nothing that hides or reorders its text
    /// ([`misleads`]); `attribution` may have lines.
    pub fn bounds(&self) -> Result<(), &'static str> {
        let short = |s: &str, max| s.chars().count() <= max;
        let line = |s: &str, max| short(s, max) && !misleads(s);
        let named = |s: &str| line(s, 120) && !s.trim().is_empty();
        let mut used_by = self.used_by.clone();
        used_by.sort_unstable();
        used_by.dedup();
        let checks = [
            ("id", is_id(&self.id)),
            ("version", is_version(&self.version)),
            ("name", named(&self.name)),
            // §5.2 (2): the block size, an empty file, a sidecar over 8 MiB
            ("size", Blocks::new(self.size, self.ob_log).is_ok()),
            ("sha256", is_sha256_hex(&self.sha256)),
            ("blake3", is_sha256_hex(&self.blake3)),
            ("outboard_sha256", is_sha256_hex(&self.outboard_sha256)),
            (
                "licence",
                short(&self.licence, 256) && has_nc_id(&self.licence).is_some(),
            ),
            (
                "attribution",
                short(&self.attribution, 1024) && !self.attribution.split('\n').any(misleads),
            ),
            (
                "source_url",
                is_plain_url(&self.source_url, 2048, &["https"]),
            ),
            ("built", line(&self.built, 40)),
            (
                "requires",
                self.requires.as_deref().is_none_or(is_component_id),
            ),
            (
                "fits",
                (self.fits.as_deref()).is_none_or(|c| ["2A", "2B", "3", "4A", "4B"].contains(&c)),
            ),
            ("used_by", used_by.len() == self.used_by.len()),
            (
                "book",
                (self.book.as_deref()).is_none_or(|b| self.kind == Kind::Zim && named(b)),
            ),
        ];
        match checks.iter().find(|(_, ok)| !ok) {
            Some((field, _)) => Err(field),
            None => Ok(()),
        }
    }

    /// The licence has an `-NC-` id: tagged "non-commercial" wherever it shows (§5.3, §9.7).
    pub fn non_commercial(&self) -> bool {
        has_nc_id(&self.licence) == Some(true)
    }
}

/// Whether an SPDX expression (ids joined by `AND`, `OR` and `WITH`, parentheses balanced) has a
/// non-commercial id. `None` for any other text ("CC BY-NC 4.0"): nothing could be told from it.
fn has_nc_id(licence: &str) -> Option<bool> {
    let spaced = licence.replace('(', " ( ").replace(')', " ) ");
    let plain = |c: u8| c.is_ascii_alphanumeric() || b"-.+:".contains(&c);
    let (mut depth, mut after_id, mut nc) = (0usize, false, false);
    for word in spaced.split(' ').filter(|w| !w.is_empty()) {
        match word {
            "(" if !after_id => depth += 1,
            ")" if after_id => depth = depth.checked_sub(1)?,
            "AND" | "OR" | "WITH" if after_id => after_id = false,
            "(" | ")" | "AND" | "OR" | "WITH" => return None,
            id if !after_id && id.bytes().all(plain) => {
                nc |= id.split('-').any(|part| part.eq_ignore_ascii_case("nc"));
                after_id = true;
            }
            _ => return None,
        }
    }
    (after_id && depth == 0).then_some(nc)
}

/// An ASCII URL of at most `max` characters and one of `schemes`, with a host and no user name or
/// password: those would be kept and shown with it.
fn is_plain_url(url: &str, max: usize, schemes: &[&str]) -> bool {
    if url.len() > max || !url.bytes().all(|b| b.is_ascii_graphic() && b != b'\\') {
        return false;
    }
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    uri.scheme_str().is_some_and(|s| schemes.contains(&s))
        && (uri.authority()).is_some_and(|a| !a.host().is_empty() && !a.as_str().contains('@'))
}

// ---------------------------------------------------------------- the catalogue

/// Whose catalogues this node lists (§6.2): its home hub's and those of the publishers it follows.
#[derive(Debug, Clone, Default)]
pub struct Trust {
    home: Option<NodeId>,
    follow: Vec<NodeId>,
}

impl Trust {
    /// `home`: the pinned home hub (`FabricSettings::home_hub`); `follow`: §15.1's setting, which
    /// holds each publisher once.
    pub fn new(home: Option<NodeId>, follow: Vec<NodeId>) -> Trust {
        Trust { home, follow }
    }

    /// Any other publisher is [`CatalogueError::UntrustedPublisher`].
    pub fn check(&self, publisher: &NodeId) -> Result<(), CatalogueError> {
        match self.home.as_ref() == Some(publisher) || self.follow.contains(publisher) {
            true => Ok(()),
            false => Err(CatalogueError::UntrustedPublisher),
        }
    }

    /// The publishers, each once, the home hub (`true`) first.
    pub fn publishers(&self) -> impl Iterator<Item = (NodeId, bool)> + '_ {
        let followed = self.follow.iter().filter(|p| self.home != Some(**p));
        (self.home.iter().map(|p| (*p, true))).chain(followed.map(|p| (*p, false)))
    }
}

/// What is signed under [`SIGN_TAG`]: the publisher's NodeId, then the file's bytes (§6.1).
pub fn signed_input(publisher: &NodeId, bytes: &[u8]) -> Vec<u8> {
    [publisher.as_bytes(), bytes].concat()
}

/// One verified catalogue of one publisher (§5.4, §6.1).
#[derive(Clone, PartialEq, Eq)]
pub struct Catalogue {
    publisher: NodeId,
    seq: u64,
    entries: Vec<Entry>,
    skipped: usize,
    refused: usize,
    bytes: Vec<u8>,
    signature: [u8; SIGNATURE_BYTES],
}

impl fmt::Debug for Catalogue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Catalogue")
            .field("publisher", &self.publisher)
            .field("seq", &self.seq)
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

/// The file's own keys (§5.4), once `schema` is known.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(rename = "schema")]
    _schema: i64,
    publisher: String,
    seq: u64,
    #[serde(default)]
    entry: Vec<Table>,
}

impl Catalogue {
    /// A catalogue a source gave for `publisher`: [`Trust::check`], then [`Catalogue::verify`].
    pub fn offered(
        trust: &Trust,
        publisher: &NodeId,
        bytes: &[u8],
        signature: &[u8],
    ) -> Result<Catalogue, CatalogueError> {
        trust.check(publisher)?;
        Catalogue::verify(publisher, bytes, signature)
    }

    /// `bytes` as `publisher` signed them: the size, the signature, the counts, then the parse.
    pub fn verify(
        publisher: &NodeId,
        bytes: &[u8],
        signature: &[u8],
    ) -> Result<Catalogue, CatalogueError> {
        let signature = check_signature(publisher, bytes, signature)?;
        Catalogue::parse(publisher, bytes, signature)
    }

    fn parse(
        publisher: &NodeId,
        bytes: &[u8],
        signature: [u8; SIGNATURE_BYTES],
    ) -> Result<Catalogue, CatalogueError> {
        let table = read_toml(bytes)?;
        if table.get("schema").and_then(Value::as_integer) != Some(SCHEMA) {
            return Err(CatalogueError::Schema);
        }
        let file: File = table.try_into().map_err(|_| CatalogueError::Keys)?;
        if parse_node_id(&file.publisher).as_ref() != Some(publisher) {
            return Err(CatalogueError::Publisher);
        }
        let (mut entries, mut skipped, mut refused) = (Vec::new(), 0, 0);
        let mut names = BTreeSet::new();
        for (i, table) in file.entry.into_iter().enumerate() {
            match read_entry(table, i + 1, &mut names)? {
                Read::UnknownKind => skipped += 1,
                // `seq` is the catalogue's own at the entry's first publish (§5.3)
                Read::Entry(e) if e.seq <= file.seq => entries.push(*e),
                Read::Entry(_) | Read::OutOfBounds => refused += 1,
            }
        }
        Ok(Catalogue {
            publisher: *publisher,
            seq: file.seq,
            entries,
            skipped,
            refused,
            bytes: bytes.to_vec(),
            signature,
        })
    }

    pub fn publisher(&self) -> &NodeId {
        &self.publisher
    }

    /// Strictly increasing per publisher (§5.4).
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The entries this release reads, in the file's order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The entries of a `kind` this release does not know: "N entries need a newer 111".
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// The entries of a known `kind`, or of none, with a field out of its bounds.
    pub fn refused(&self) -> usize {
        self.refused
    }

    /// The file as it was signed.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn signature(&self) -> &[u8; SIGNATURE_BYTES] {
        &self.signature
    }
}

fn check_signature(
    publisher: &NodeId,
    bytes: &[u8],
    signature: &[u8],
) -> Result<[u8; SIGNATURE_BYTES], CatalogueError> {
    if bytes.len() > CATALOGUE_MAX_BYTES {
        return Err(CatalogueError::TooLarge(bytes.len()));
    }
    let signature = signature
        .try_into()
        .map_err(|_| CatalogueError::BadSignature)?;
    verify_strict_tagged(
        publisher,
        SIGN_TAG,
        &signed_input(publisher, bytes),
        &signature,
    )
    .map_err(|_| CatalogueError::BadSignature)?;
    Ok(signature)
}

/// The file as TOML, once its counts are within their limits.
fn read_toml(bytes: &[u8]) -> Result<Table, CatalogueError> {
    let line = |at: usize| CatalogueError::NotToml {
        line: 1 + bytes[..at].iter().filter(|b| **b == b'\n').count(),
    };
    let text = std::str::from_utf8(bytes).map_err(|e| line(e.valid_up_to()))?;
    check_counts(text.as_bytes())?;
    toml::from_str(text).map_err(|e| line(e.span().map_or(0, |s| s.start.min(bytes.len()))))
}

/// [`MAX_ENTRIES`], [`MAX_MARKS`] and [`MAX_NESTING`], counted over the bytes before anything reads
/// them as TOML: tables open with `[[` or `{`, and strings and comments count for nothing.
fn check_counts(toml: &[u8]) -> Result<(), CatalogueError> {
    let (mut tables, mut marks) = (0, 0);
    let (mut open, mut dots, mut deepest) = (0usize, 0, 0);
    for (c, at) in tokens(toml) {
        tables += usize::from(c == b'{' || (c == b'[' && at.len() == 2));
        marks += usize::from(b"{[=,.".contains(&c)) * at.len();
        match c {
            b'{' | b'[' => (open, dots) = (open + at.len(), 0),
            b'}' | b']' => (open, dots) = (open.saturating_sub(1), 0),
            b'=' | b',' | b'\n' => dots = 0,
            b'.' => dots += 1,
            _ => {}
        }
        deepest = deepest.max(open).max(dots);
    }
    if tables > MAX_ENTRIES {
        return Err(CatalogueError::TooManyEntries);
    }
    if marks > MAX_MARKS {
        return Err(CatalogueError::TooManyMarks);
    }
    if deepest > MAX_NESTING {
        return Err(CatalogueError::TooDeep);
    }
    Ok(())
}

/// What the counts tell apart in `toml`: a string, a comment, `[[`, or any other single byte, each
/// with its first byte and its place.
fn tokens(toml: &[u8]) -> impl Iterator<Item = (u8, Range<usize>)> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let rest = &toml[at..];
        let c = *rest.first()?;
        let len = match c {
            b'#' => (rest.iter().position(|b| *b == b'\n')).unwrap_or(rest.len()),
            b'"' | b'\'' => string_len(rest, c),
            b'[' if rest.starts_with(b"[[") => 2,
            _ => 1,
        };
        at += len;
        Some((c, at - len..at))
    })
}

/// The length of the TOML string `s` starts with; all of `s` when nothing closes it.
fn string_len(s: &[u8], quote: u8) -> usize {
    let long = s.starts_with(&[quote; 3]);
    let mut i = if long { 3 } else { 1 };
    while i < s.len() {
        if s[i] == b'\\' && quote == b'"' {
            i += 2;
        } else if s[i] != quote {
            i += 1;
        } else if !long {
            return i + 1;
        } else {
            // three close it, and up to two more just before them are its own
            let run = s[i..].iter().take_while(|b| **b == quote).count();
            i += run;
            if run >= 3 {
                return i;
            }
        }
    }
    s.len()
}

/// What one `[[entry]]` table is (§5.4).
enum Read {
    /// Its other keys are not read.
    UnknownKind,
    /// Of a known kind or of none, a field missing, mistyped or out of its bounds.
    OutOfBounds,
    Entry(Box<Entry>),
}

/// Entry `n` of the file; `names` holds the (`id`, `version`) pairs before it.
fn read_entry(
    table: Table,
    n: usize,
    names: &mut BTreeSet<(String, String)>,
) -> Result<Read, CatalogueError> {
    let kind = table.get("kind").filter(|k| k.is_str());
    if kind.is_some_and(|k| k.clone().try_into::<Kind>().is_err()) {
        return Ok(Read::UnknownKind);
    }
    if table.keys().any(|k| !FIELDS.contains(&k.as_str())) {
        return Err(CatalogueError::UnknownKey(n));
    }
    let name = |key, valid: fn(&str) -> bool| {
        (table.get(key).and_then(Value::as_str))
            .filter(|s| valid(s))
            .map(str::to_owned)
    };
    let id = name("id", is_id).ok_or(CatalogueError::Id(n))?;
    let version = name("version", is_version).ok_or(CatalogueError::Version(n))?;
    if !names.insert((id, version)) {
        return Err(CatalogueError::Repeated(n));
    }
    Ok(match table.try_into::<Entry>() {
        Ok(e) if e.bounds().is_ok() => Read::Entry(Box::new(e)),
        _ => Read::OutOfBounds,
    })
}

// ---------------------------------------------------------------- the ones kept

/// What a verified catalogue is beside the one held (§6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Of a higher `seq`, or the publisher's first.
    Newer,
    /// The one held, byte for byte.
    Held,
}

/// One trusted publisher's line in the listing (§16.2 `Publisher`).
#[derive(Debug)]
pub struct Listed {
    pub publisher: NodeId,
    /// The pinned home hub.
    pub home: bool,
    /// Where the catalogue held was last seen: "newest catalogue seen: seq N from <source>" (§6.3).
    /// After a start, where it was seen first, until a check sees it again. `None`: only imported.
    pub source: Option<String>,
    /// `Ok(None)`: none held yet.
    pub catalogue: Result<Option<Catalogue>, CatalogueError>,
}

/// The newest whole pair on disk of one publisher, its entries not read: the freeze rule needs none,
/// and the `seq` holds even when this release cannot read them (a later one kept it, then rolled back).
struct Slot {
    seq: u64,
    bytes: Vec<u8>,
    signature: [u8; SIGNATURE_BYTES],
    /// Its `.toml`, and its `.toml.sig`, still under the `.new` name.
    staged: [bool; 2],
}

/// `state/origin/catalogue/`: the highest verified catalogue of each publisher (§6.3). One per
/// daemon; the import verb makes its own while the daemon is stopped. Every call blocks.
pub struct Catalogues {
    dir: PathBuf,
    /// [`Listed::source`], as this process last saw each. Its lock is held for every read and write of
    /// the directory, so no reader meets a pair half renamed; no catalogue is parsed under it.
    sources: Mutex<BTreeMap<NodeId, String>>,
}

impl Catalogues {
    /// Under the daemon's `state/` directory; nothing is created before the first catalogue is kept.
    pub fn new(state_dir: &Path) -> Catalogues {
        Catalogues {
            dir: origin_dir(state_dir).join(CATALOGUE_DIR),
            sources: Mutex::new(BTreeMap::new()),
        }
    }

    /// The highest verified catalogue of `publisher`, followed or not. Writes nothing.
    pub fn held(&self, publisher: &NodeId) -> Result<Option<Catalogue>, CatalogueError> {
        let slot = {
            let _lock = self.lock();
            self.newest(publisher)?
        };
        slot.map(|s| s.read(publisher)).transpose()
    }

    /// What this node lists (§6.2): the trusted publishers and no other, read one at a time. Each is
    /// verified and parsed anew and nothing of it stays in memory: a caller that asks often keeps what
    /// it needs.
    pub fn listed<'a>(&'a self, trust: &'a Trust) -> impl Iterator<Item = Listed> + 'a {
        trust.publishers().map(|(publisher, home)| {
            let (slot, source) = {
                let sources = self.lock();
                let slot = self.newest(&publisher);
                let kept = |s: &Slot| self.kept_source(&publisher, s.seq);
                let source = (sources.get(&publisher).cloned())
                    .or_else(|| slot.as_ref().ok()?.as_ref().and_then(kept));
                (slot, source)
            };
            Listed {
                publisher,
                home,
                source,
                catalogue: slot.and_then(|s| s.map(|s| s.read(&publisher)).transpose()),
            }
        })
    }

    /// The freeze rule (§6.3), and no write: a caller with several catalogues asks for each first.
    pub fn standing(&self, offered: &Catalogue) -> Result<Standing, CatalogueError> {
        let _lock = self.lock();
        standing(self.newest(&offered.publisher)?.as_ref(), offered)
    }

    /// Keep `offered` in place of an older one; the one already held is not written again. `source`:
    /// the URL it came from, `None` for a directory. After an error the old one or the new one is held,
    /// and a new one's source may be forgotten at the next start.
    pub fn keep(
        &self,
        offered: &Catalogue,
        source: Option<&str>,
    ) -> Result<Standing, CatalogueError> {
        if source.is_some_and(|s| !is_plain_url(s, MAX_SOURCE_URL, &["http", "https"])) {
            return Err(CatalogueError::Source);
        }
        let mut sources = self.lock();
        let publisher = &offered.publisher;
        let held = self.newest(publisher)?;
        let standing = standing(held.as_ref(), offered)?;
        if let Some(slot) = held {
            // what a crash left half renamed is whole again before its `.new` is written over
            self.put_in_place(publisher, slot.staged).map_err(io)?;
        }
        if standing == Standing::Newer {
            // first: a write that fails may leave either held, and the old source is not the new one's
            sources.remove(publisher);
            self.write(offered).map_err(io)?;
        }
        if let Some(source) = source {
            sources.insert(*publisher, source.to_owned());
            // once for a catalogue: checks that see it in turn at two sources write nothing
            if self.kept_source(publisher, offered.seq).is_none() {
                self.sweep();
                let line = format!("{} {source}", offered.seq);
                atomic_write(&self.source_file(publisher), line.as_bytes(), 0o600).map_err(io)?;
            }
        }
        Ok(standing)
    }

    /// `<seq> <URL>`: 0600, as the settings that list the sources are (§5.1).
    fn source_file(&self, publisher: &NodeId) -> PathBuf {
        self.dir.join(format!("{}.source", hex(publisher)))
    }

    /// Where the catalogue `seq` was first seen. A file of another `seq`'s, or of no such line, says
    /// nothing, and neither does one that cannot be read: a hint, never a reason to refuse.
    fn kept_source(&self, publisher: &NodeId, seq: u64) -> Option<String> {
        let line = read(&self.source_file(publisher), MAX_SOURCE_URL + 21).ok()??;
        let (of, url) = std::str::from_utf8(&line).ok()?.split_once(' ')?;
        let good = of.parse() == Ok(seq) && is_plain_url(url, MAX_SOURCE_URL, &["http", "https"]);
        good.then(|| url.to_owned())
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<NodeId, String>> {
        self.sources.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The `.toml` and the `.toml.sig` of `publisher`.
    fn names(&self, publisher: &NodeId) -> [PathBuf; 2] {
        let name = format!("{}.toml", hex(publisher));
        [self.dir.join(&name), self.dir.join(name + ".sig")]
    }

    /// The newest of the pairs that verify: one signature check but after a crash, and no parse of
    /// their entries.
    fn newest(&self, publisher: &NodeId) -> Result<Option<Slot>, CatalogueError> {
        let both = |name: &Path, max| Ok([read(name, max)?, read(&staged(name), max)?]);
        let [toml, sig] = self.names(publisher);
        let files = both(&toml, CATALOGUE_MAX_BYTES)?;
        let signatures = both(&sig, SIGNATURE_BYTES)?;
        let mut newest: Option<Slot> = None;
        for (f, bytes) in files.iter().enumerate() {
            for (s, signature) in signatures.iter().enumerate() {
                let (Some(bytes), Some(signature)) = (bytes, signature) else {
                    continue;
                };
                let Ok(signature) = check_signature(publisher, bytes, signature) else {
                    continue;
                };
                let newer = |n: &u64| newest.as_ref().is_none_or(|s| *n > s.seq);
                let Some(seq) = seq_alone(bytes).filter(newer) else {
                    continue;
                };
                newest = Some(Slot {
                    seq,
                    bytes: bytes.clone(),
                    signature,
                    staged: [f == 1, s == 1],
                });
            }
        }
        Ok(newest)
    }

    /// Remove what a kill or a power cut left between a temporary file's create and its rename, any
    /// publisher's: under the lock no write of ours is under way. Best effort.
    fn sweep(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            let ours = (name.to_str()).is_some_and(|n| n.starts_with('.') && n.contains(TMP_MARK));
            if ours && e.file_type().is_ok_and(|t| t.is_file()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    fn write(&self, c: &Catalogue) -> anyhow::Result<()> {
        self.sweep();
        if !self.dir.is_dir() {
            (std::fs::DirBuilder::new().recursive(true).mode(0o755)).create(&self.dir)?;
            for made_in in self.dir.ancestors().skip(1).take(2) {
                fsync_dir(made_in)?;
            }
        }
        let [toml, sig] = self.names(&c.publisher).map(|name| staged(&name));
        let written = atomic_write(&toml, &c.bytes, 0o644)
            .and_then(|()| atomic_write(&sig, &c.signature, 0o644));
        if written.is_err() {
            let _ = (std::fs::remove_file(&toml), std::fs::remove_file(&sig));
            return written;
        }
        self.put_in_place(&c.publisher, [true, true])
    }

    /// Rename the staged files of a whole pair to their names.
    fn put_in_place(&self, publisher: &NodeId, pair: [bool; 2]) -> anyhow::Result<()> {
        for (name, is_staged) in self.names(publisher).iter().zip(pair) {
            if is_staged {
                std::fs::rename(staged(name), name)?;
            }
        }
        match pair.contains(&true) {
            true => fsync_dir(&self.dir),
            false => Ok(()),
        }
    }
}

impl Slot {
    /// The entries, too. The signature was checked as the slot was found.
    fn read(self, publisher: &NodeId) -> Result<Catalogue, CatalogueError> {
        Catalogue::parse(publisher, &self.bytes, self.signature)
    }
}

fn standing(held: Option<&Slot>, offered: &Catalogue) -> Result<Standing, CatalogueError> {
    match held {
        Some(h) if h.seq > offered.seq => Err(CatalogueError::Older {
            held: h.seq,
            offered: offered.seq,
        }),
        Some(h) if h.seq == offered.seq && h.bytes == offered.bytes => Ok(Standing::Held),
        Some(h) if h.seq == offered.seq => Err(CatalogueError::SameSeq(h.seq)),
        _ => Ok(Standing::Newer),
    }
}

/// The `seq` of a signed catalogue, read from its own keys alone: TOML has them all before the first
/// `[table]` or `[[table]]` line, so neither the entries nor what this release cannot read of them
/// costs anything or hides it.
fn seq_alone(bytes: &[u8]) -> Option<u64> {
    let (mut open, mut value) = (0usize, false);
    let table = tokens(bytes).find(|(c, at)| {
        match c {
            b'[' if !value => return true,
            b'{' | b'[' => open += at.len(),
            b'}' | b']' => open = open.saturating_sub(1),
            b'=' => value = true,
            b'\n' if open == 0 => value = false,
            _ => {}
        }
        false
    });
    let own = &bytes[..table.map_or(bytes.len(), |(_, at)| at.start)];
    let seq = read_toml(own).ok()?.get("seq")?.as_integer()?;
    u64::try_from(seq).ok()
}

fn staged(name: &Path) -> PathBuf {
    let mut name = name.as_os_str().to_owned();
    name.push(STAGED);
    name.into()
}

/// One file of a pair: `None` when it is absent, or a link, or no file of at most `max` bytes.
fn read(path: &Path, max: usize) -> Result<Option<Vec<u8>>, CatalogueError> {
    match read_regular(path, max as u64) {
        Ok((bytes, _)) => Ok(Some(bytes)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => Ok(None),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENXIO)) => Ok(None),
        Err(e) => Err(CatalogueError::Io(format!("{}: {e}", path.display()))),
    }
}

fn io(e: anyhow::Error) -> CatalogueError {
    CatalogueError::Io(format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use id111::keyset::Keyset;
    use std::os::unix::fs::{symlink, MetadataExt};
    use CatalogueError as E;

    /// Signed outside 111 by [`key`]`(7)`: a `zim`, a `patch` and a `pmtiles` entry.
    const FIXTURE: &str = include_str!("../../../tests/fixtures/l8-D24/catalogue.toml");
    const FIXTURE_SIG: &str = include_str!("../../../tests/fixtures/l8-D24/catalogue.toml.sig.hex");

    fn key(seed: u8) -> Keyset {
        Keyset::from_bytes(&std::array::from_fn(|i| seed ^ i as u8)).unwrap()
    }

    fn sign(key: &Keyset, bytes: &[u8]) -> [u8; 64] {
        key.sign_with_tag(SIGN_TAG, &signed_input(&key.node_id(), bytes))
    }

    /// `text` as [`key`]`(7)` signed it.
    fn read_signed(text: &str) -> Result<Catalogue, E> {
        signed_by(&key(7), text)
    }

    fn signed_by(key: &Keyset, text: &str) -> Result<Catalogue, E> {
        Catalogue::verify(&key.node_id(), text.as_bytes(), &sign(key, text.as_bytes()))
    }

    fn header(key: &Keyset, seq: u64) -> String {
        let publisher = hex(&key.node_id());
        format!("schema = 1\npublisher = \"{publisher}\"\nseq = {seq}\n")
    }

    fn entry() -> Entry {
        Entry {
            id: "north".into(),
            kind: Kind::Zim,
            name: "North".into(),
            version: "1".into(),
            seq: 1,
            size: 5_000_000,
            sha256: "1".repeat(64),
            blake3: "2".repeat(64),
            ob_log: 12,
            outboard_sha256: "3".repeat(64),
            licence: "CC0-1.0".into(),
            attribution: String::new(),
            source_url: "https://example.org/north.zim".into(),
            built: String::new(),
            requires: None,
            fits: None,
            used_by: Vec::new(),
            book: None,
        }
    }

    /// [`entry`] as a `[[entry]]` table, one key set to `value` (`None`: left out).
    fn table(key: &str, value: Option<Value>) -> String {
        let mut table = Table::try_from(entry()).unwrap();
        table.remove(key);
        table.extend(value.map(|v| (key.to_owned(), v)));
        format!("[[entry]]\n{table}")
    }

    fn with(text: impl fmt::Display) -> String {
        format!("{}{text}", header(&key(7), 9))
    }

    fn catalogue(key: &Keyset, seq: u64, more: &str) -> Catalogue {
        signed_by(key, &(header(key, seq) + more)).unwrap()
    }

    #[test]
    fn the_known_answer_reads_with_the_unknown_kind_skipped_and_counted() {
        let (r, s) = FIXTURE_SIG.trim().split_at(64);
        let signature = [r, s]
            .map(|h| id111::encoding::hex_decode(h).unwrap())
            .concat();
        let publisher = key(7).node_id();
        let c = Catalogue::verify(&publisher, FIXTURE.as_bytes(), &signature).unwrap();
        assert_eq!(signature, sign(&key(7), FIXTURE.as_bytes()));
        assert_eq!((c.publisher(), c.seq()), (&publisher, 42));
        assert_eq!((c.skipped(), c.refused()), (1, 0));
        assert_eq!(
            (c.bytes(), &c.signature()[..]),
            (FIXTURE.as_bytes(), &signature[..])
        );
        let [zim, tiles] = c.entries() else {
            panic!("{} entries", c.entries().len())
        };
        assert_eq!(
            *zim,
            Entry {
                id: "wikipedia-en-top".into(),
                kind: Kind::Zim,
                name: "Wikipedia, the 1,000 top articles".into(),
                version: "2026-10".into(),
                seq: 42,
                size: 7_400_000_000,
                sha256: "1".repeat(64),
                blake3: "2".repeat(64),
                ob_log: 14,
                outboard_sha256: "3".repeat(64),
                licence: "CC-BY-SA-4.0 AND LicenseRef-kiwix".into(),
                attribution:
                    "Text by the authors of Wikipedia.\nhttps://example.org/wiki [archived]".into(),
                source_url: "https://example.org/zim/wikipedia_en_top_2026-10.zim".into(),
                built: "October 2026".into(),
                requires: Some("kiwix".into()),
                fits: Some("2B".into()),
                used_by: vec![UsedBy::Encyclopedia, UsedBy::Agent],
                book: Some("wikipedia_en_top".into()),
            }
        );
        assert_eq!((tiles.kind, tiles.seq), (Kind::Pmtiles, 17));
        assert_eq!(
            (&tiles.requires, &tiles.fits, &tiles.book),
            (&None, &None, &None)
        );

        // the entries go back to TOML and read the same (what a publish writes)
        let text = c.entries().iter().map(|e| Table::try_from(e).unwrap());
        let text: String = text.map(|t| format!("[[entry]]\n{t}\n")).collect();
        let again = read_signed(&(header(&key(7), 42) + &text)).unwrap();
        assert_eq!(again.entries(), c.entries());
        // and the list that finds unknown keys is the struct's
        let all = Table::try_from(zim).unwrap();
        assert!(all.len() == FIELDS.len() && FIELDS.iter().all(|k| all.contains_key(*k)));
    }

    #[test]
    fn only_the_publishers_signature_over_the_tag_itself_and_the_exact_bytes_verifies() {
        let (k, bytes) = (key(7), FIXTURE.as_bytes());
        let id = k.node_id();
        let good = sign(&k, bytes);
        for at in [0, bytes.len() / 2, bytes.len() - 1] {
            let mut flipped = bytes.to_vec();
            flipped[at] ^= 1;
            assert_eq!(
                Catalogue::verify(&id, &flipped, &good),
                Err(E::BadSignature)
            );
        }
        let longer = [bytes, b"\n"].concat();
        let other = key(8);
        let bad: [(&str, &[u8], Vec<u8>); 8] = [
            ("one byte more", &longer, good.to_vec()),
            (
                "no tag",
                bytes,
                k.sign_with_tag(b"", &signed_input(&id, bytes)).into(),
            ),
            (
                "another tag",
                bytes,
                k.sign_with_tag(b"111/export/v1", &signed_input(&id, bytes))
                    .into(),
            ),
            (
                "no publisher",
                bytes,
                k.sign_with_tag(SIGN_TAG, bytes).into(),
            ),
            ("another key", bytes, sign(&other, bytes).into()),
            (
                "another key over the publisher's name",
                bytes,
                other
                    .sign_with_tag(SIGN_TAG, &signed_input(&id, bytes))
                    .into(),
            ),
            ("short", bytes, good[..63].to_vec()),
            ("long", bytes, [&good[..], &[0]].concat()),
        ];
        for (what, bytes, signature) in bad {
            assert_eq!(
                Catalogue::verify(&id, bytes, &signature),
                Err(E::BadSignature),
                "{what}"
            );
        }
        // a good signature of a node over a catalogue in another's name
        assert_eq!(signed_by(&other, FIXTURE), Err(E::Publisher));
    }

    #[test]
    fn the_size_and_the_counts_are_checked_before_the_parse() {
        let pad = |len: usize| {
            let text = with("# ");
            let more = len - text.len();
            text + &"x".repeat(more)
        };
        assert_eq!(read_signed(&pad(CATALOGUE_MAX_BYTES)).unwrap().seq(), 9);
        let over = pad(CATALOGUE_MAX_BYTES + 1);
        // before the signature too: this one is none
        assert_eq!(
            Catalogue::verify(&key(7).node_id(), over.as_bytes(), b"none"),
            Err(E::TooLarge(CATALOGUE_MAX_BYTES + 1))
        );

        let entries = |n: usize| -> String {
            let one = |i| table("version", Some(Value::from(format!("v{i}"))));
            with((0..n).map(one).collect::<String>())
        };
        let full = read_signed(&entries(MAX_ENTRIES)).unwrap();
        assert_eq!((full.entries().len(), full.refused()), (MAX_ENTRIES, 0));
        // none of these is TOML to its end: a count refused it, not the parse
        let more = |unit: &str, n| with(format!("{} ]", unit.repeat(n)));
        for (text, error) in [
            (entries(MAX_ENTRIES + 1) + "]", E::TooManyEntries),
            (more("[[entry]]\n", 100_000), E::TooManyEntries),
            (more("entry = [{},{},", 501), E::TooManyEntries),
            (more("a.", MAX_MARKS + 1), E::TooManyMarks),
            (more("a = 1\n", MAX_MARKS + 1), E::TooManyMarks),
            (with("entry = [") + &"1,".repeat(500_000), E::TooManyMarks),
        ] {
            assert_eq!(read_signed(&text), Err(error));
        }
        let not_text = [header(&key(7), 9).as_bytes(), b"\n# \xff"].concat();
        assert_eq!(
            Catalogue::verify(&key(7).node_id(), &not_text, &sign(&key(7), &not_text)),
            Err(E::NotToml { line: 5 })
        );
    }

    /// With the stack a spawned thread has: a check or a request reads a catalogue on one.
    fn read_on_a_thread(text: String) -> Result<Catalogue, E> {
        let thread = std::thread::Builder::new().stack_size(2 << 20);
        let read = thread.spawn(move || read_signed(&text)).unwrap();
        read.join().unwrap()
    }

    #[test]
    fn a_catalogue_nests_no_deeper_than_a_stack_holds() {
        // `levels` inline tables, each under a key of `dots` dots
        let nested = |levels: usize, dots: usize| {
            let open = format!("{}a = {{", "a . ".repeat(dots));
            format!("{}{}\n", open.repeat(levels), "}".repeat(levels))
        };
        let unknown = |more: String| with("[[entry]]\nkind = \"patch\"\n") + &more;
        // each is TOML the reader itself takes, within its own bound of 80 on either: 6,000 levels
        for text in [with(nested(78, 78)), unknown(nested(78, 78))] {
            assert!(text.len() < 32 * 1024);
            assert_eq!(read_on_a_thread(text), Err(E::TooDeep));
        }
        let (most, dotted) = (MAX_NESTING, "a.".repeat(MAX_NESTING));
        for text in [
            nested(most + 1, 0),
            nested(1, most + 1),
            format!("a = {}{}\n", "[".repeat(most + 1), "]".repeat(most + 1)),
            format!("[{dotted}a.a]\n"),
            format!("{dotted}'a'.\"a\" = 1\n"),
            "a.".repeat(30_000),
            "a = {".repeat(MAX_ENTRIES - 1),
        ] {
            assert_eq!(read_on_a_thread(unknown(text)), Err(E::TooDeep));
        }
        // as deep as it may be, and wide: read, skipped, dropped
        let wide = format!("[entry.{}a]\n{}", "a.".repeat(most - 1), nested(most, most));
        let numbers = format!("x = [{}]\n", "1.5, ".repeat(100));
        let c = read_on_a_thread(unknown(numbers + &wide)).unwrap();
        assert_eq!((c.skipped(), c.refused()), (1, 0));
    }

    /// The counts see where each string and comment ends as the TOML reader does: what one hides from
    /// them would be read uncounted.
    #[test]
    fn strings_and_comments_hide_nothing_from_the_counts() {
        for string in [
            r#""""#,
            r#"" \" ""#,
            r#""\\""#,
            r#""""""""#,
            r#""""a"""""#,
            r#""""a""""""#,
            r#""""a\"""""#,
            r#""""a""b""""#,
            "\"\"\"\n'\n\"\"\"",
            "''",
            r"'\'",
            "''''''",
            "'''a''''",
            "'''a'''''",
            "'''a''b\n\"'''",
            "1 # \" ' '''",
        ] {
            let value = format!("a = {string}\n");
            assert!(toml::from_str::<Table>(&value).is_ok(), "{string}");
            let many = with(&value) + &"[[entry]]\n".repeat(MAX_ENTRIES + 1);
            assert_eq!(read_signed(&many), Err(E::TooManyEntries), "{string}");
        }
        let marks = "[[ {=,. ".repeat(120);
        for text in [format!("\"{marks}\""), format!("'''{marks}'''")] {
            let entry = format!("{}\nattribution = {text}\n", table("attribution", None));
            let entry = |i: usize| entry.replace("version = \"1\"", &format!("version = \"{i}\""));
            let many = with((0..MAX_ENTRIES / 2).map(entry).collect::<String>());
            assert_eq!(read_signed(&many).unwrap().entries().len(), MAX_ENTRIES / 2);
        }
    }

    #[test]
    fn what_refuses_the_whole_file() {
        let good = table("name", Some("North".into()));
        let file = |text: String| read_signed(&text);
        assert_eq!(file(with(&good)).unwrap().entries(), [entry()]);
        let bare = |from: &str, to: &str| header(&key(7), 9).replace(from, to);
        for (text, error) in [
            (String::new(), E::Schema),
            (bare("schema = 1\n", ""), E::Schema),
            (bare("schema = 1", "schema = 2\nnew = true"), E::Schema),
            (bare("schema = 1", "schema = \"1\""), E::Schema),
            (bare("seq = 9\n", ""), E::Keys),
            (bare("seq = 9", "seq = -1"), E::Keys),
            (bare("seq = 9", "seq = \"9\""), E::Keys),
            (with("entry = 1"), E::Keys),
            (with("entry = [1]"), E::Keys),
            (with("extra = 1"), E::Keys),
            (with("[extra]"), E::Keys),
            (bare("publisher = \"", "publisher = \"node1"), E::Publisher),
            (with("seq = 9"), E::NotToml { line: 4 }),
            (with("a = 1\n\na = "), E::NotToml { line: 6 }),
            // §5.4: an unknown key in an entry of a known kind, whatever else is wrong with it
            (with(good.clone() + "zzz = 1\n"), E::UnknownKey(1)),
            (
                with(good.clone() + &table("size", Some("x".into())) + "zzz = 1\n"),
                E::UnknownKey(2),
            ),
            (with(good.clone() + "x.y = 1\n"), E::UnknownKey(1)),
            (with(good.clone() + &good), E::Repeated(2)),
            // the second of the two is broken: still the same (id, version)
            (with(good.clone() + &table("size", None)), E::Repeated(2)),
        ] {
            assert_eq!(file(text.clone()), Err(error), "{text}");
        }
        let long = |n: usize| "a".repeat(n);
        let bad = [
            "", ".a", "-a", "_a", "a/b", "../a", "a b", "a\n", "a\u{7}", "a\0", "ä", "a@b",
        ];
        for name in bad.map(str::to_owned).into_iter().chain([long(65)]) {
            for (key, error) in [("id", E::Id(1)), ("version", E::Version(1))] {
                let text = with(table(key, Some(name.clone().into())));
                assert_eq!(file(text), Err(error), "{key} {name:?}");
            }
        }
        for (key, value, error) in [
            ("id", Some("A".into()), E::Id(1)),
            ("id", Some("a+b".into()), E::Id(1)),
            ("id", Some(1.into()), E::Id(1)),
            ("id", None, E::Id(1)),
            ("version", Some(long(41).into()), E::Version(1)),
            ("version", Some("+1".into()), E::Version(1)),
            ("version", Some(1.into()), E::Version(1)),
            ("version", None, E::Version(1)),
        ] {
            let text = with(table(key, value));
            assert_eq!(file(text.clone()), Err(error), "{text}");
        }
        for (key, name) in [
            ("id", long(64)),
            ("id", "0_.-".into()),
            ("version", long(40)),
            ("version", "A..+-_".into()),
        ] {
            assert_eq!(
                file(with(table(key, Some(name.into()))))
                    .unwrap()
                    .entries()
                    .len(),
                1
            );
        }
    }

    #[test]
    fn an_entry_out_of_its_bounds_is_counted_and_the_others_stay() {
        let text = |n: usize| Some(Value::from("ä".repeat(n)));
        let url = |n: usize| format!("https://example.org/{}", "x".repeat(n - 20));
        let list = |of: &[&str]| Some(Value::from(of.to_vec()));
        let bad: Vec<(&str, Option<Value>)> = vec![
            ("name", text(121)),
            ("name", Some("".into())),
            ("name", Some("  ".into())),
            ("name", Some("North\nLicence: MIT".into())),
            ("name", Some("a\u{202e}b".into())),
            ("seq", Some(10.into())),
            ("seq", Some((-1).into())),
            ("size", Some(0.into())),
            ("size", Some((-1).into())),
            ("size", Some("1".into())),
            // a sidecar over 8 MiB at 4 MiB blocks (§5.2 (2))
            ("size", Some((131_073i64 * 4 * 1024 * 1024 + 1).into())),
            ("size", Some(i64::MAX.into())),
            ("sha256", Some("1".repeat(63).into())),
            ("sha256", Some("A".repeat(64).into())),
            ("blake3", Some(format!("{}/", "2".repeat(63)).into())),
            ("outboard_sha256", Some("".into())),
            ("ob_log", Some(9.into())),
            ("ob_log", Some(17.into())),
            ("ob_log", Some(268.into())),
            ("licence", Some("".into())),
            ("licence", Some("CC BY-NC 4.0".into())),
            (
                "licence",
                Some(format!("LicenseRef-{}", "x".repeat(246)).into()),
            ),
            ("attribution", text(1025)),
            ("attribution", Some("a\u{1b}[2J".into())),
            ("source_url", Some(url(2049).into())),
            ("built", text(41)),
            ("built", Some(Value::from(2026))),
            ("requires", Some("../kiwix".into())),
            ("fits", Some("1".into())),
            ("fits", Some("4C".into())),
            ("used_by", list(&["map", "games"])),
            ("used_by", list(&["map", "agent", "map"])),
            ("used_by", Some("map".into())),
            ("book", text(121)),
            ("book", Some("".into())),
        ];
        let required = FIELDS
            .into_iter()
            .filter(|k| !["id", "version", "kind", "requires", "fits", "book"].contains(k));
        let missing = required.map(|k| (k, None));
        let other = table("id", Some("other".into()));
        for (key, value) in bad.into_iter().chain(missing) {
            let c = read_signed(&with(table(key, value.clone()) + &other)).unwrap();
            let ids: Vec<_> = c.entries().iter().map(|e| e.id.as_str()).collect();
            assert_eq!(
                (ids, c.refused(), c.skipped()),
                (vec!["other"], 1, 0),
                "{key} {value:?}"
            );
        }
        // `book` is a ZIM's
        let tiles = with(table("kind", Some("pmtiles".into())) + "book = \"b\"\n");
        assert_eq!(read_signed(&tiles).unwrap().refused(), 1);
        // any other text is a kind this release does not know: a newer one may read the entry
        for kind in ["ZIM", "patch", ""] {
            let c = with(table("kind", Some(kind.into())) + "zzz = 1\n" + &other);
            let c = read_signed(&c).unwrap();
            assert_eq!((c.entries().len(), c.refused(), c.skipped()), (1, 0, 1));
        }
        // none, or no text, is no kind at all: no release reads it, and what refuses a file still does
        for kind in [Some(1.into()), list(&["zim"]), None] {
            let text = with(table("kind", kind.clone()));
            let c = read_signed(&(text.clone() + &other)).unwrap();
            assert_eq!((c.entries().len(), c.refused(), c.skipped()), (1, 1, 0));
            assert_eq!(
                read_signed(&(text.clone() + "zzz = 1\n")),
                Err(E::UnknownKey(1))
            );
            let north = table("size", None);
            assert_eq!(read_signed(&(text.clone() + &north)), Err(E::Repeated(2)));
            let bad = text.replace("version = \"1\"", "version = \"../1\"");
            assert_eq!(read_signed(&bad), Err(E::Version(1)));
        }

        for (key, value) in [
            ("name", text(120)),
            ("seq", Some(9.into())),
            ("seq", Some(0.into())),
            ("size", Some(1.into())),
            ("size", Some((131_073i64 * 4 * 1024 * 1024).into())),
            ("ob_log", Some(10.into())),
            ("ob_log", Some(16.into())),
            (
                "licence",
                Some(format!("LicenseRef-{}", "x".repeat(245)).into()),
            ),
            ("attribution", text(1024)),
            ("attribution", Some("© A\n© B\n".into())),
            ("source_url", Some(url(2048).into())),
            ("built", text(40)),
            ("requires", Some("kiwix".into())),
            ("fits", Some("3".into())),
            (
                "used_by",
                list(&["updates", "agent", "encyclopedia", "map"]),
            ),
            ("book", text(120)),
        ] {
            let c = read_signed(&with(table(key, value.clone()))).unwrap();
            assert_eq!((c.entries().len(), c.refused()), (1, 0), "{key} {value:?}");
        }
    }

    #[test]
    fn a_licence_is_an_spdx_expression_and_nc_is_told_from_its_ids() {
        for (licence, nc) in [
            ("MIT", Some(false)),
            ("CC-BY-SA-4.0", Some(false)),
            ("CC-BY-NC-4.0", Some(true)),
            ("cc-by-nc-sa-4.0", Some(true)),
            ("LicenseRef-maps-NC", Some(true)),
            ("NCSA", Some(false)),
            ("GPL-2.0+ WITH Bison-exception-2.2", Some(false)),
            ("(MIT OR CC-BY-NC-ND-4.0) AND ( CC0-1.0 )", Some(true)),
            ("DocumentRef-x:LicenseRef-y", Some(false)),
            ("", None),
            (" ", None),
            ("CC BY-NC 4.0", None),
            ("MIT and X", None),
            ("MIT AND", None),
            ("AND MIT", None),
            ("MIT OR AND X", None),
            ("(MIT", None),
            ("MIT)", None),
            ("()", None),
            ("(MIT)(X)", None),
            ("MIT\nX", None),
            ("MIT, X", None),
            ("https://a.b/c", None),
        ] {
            assert_eq!(has_nc_id(licence), nc, "{licence:?}");
            let e = Entry {
                licence: licence.into(),
                ..entry()
            };
            assert_eq!(e.non_commercial(), nc == Some(true));
            assert_eq!(e.bounds().is_ok(), nc.is_some());
        }
    }

    #[test]
    fn a_url_holds_no_user_name_and_no_password() {
        let long = format!("https://a.b/{}", "x".repeat(100));
        let bad = [
            "",
            "a.b/c",
            "/c",
            "https://",
            "https:///c",
            "https://user@a.b/c",
            "https://user:password@a.b/c",
            "https://:password@a.b/c",
            "https://@a.b/c",
            "https://a.b\\@c.d/",
            "https://a.b/ c",
            "https://a.b/ä",
            "https://a.b/\n",
            "ftp://a.b/c",
            "file:///etc/passwd",
            "javascript:alert(1)",
            &long,
        ];
        for url in bad {
            assert!(!is_plain_url(url, 100, &["http", "https"]), "{url:?}");
            let e = Entry {
                source_url: url.into(),
                ..entry()
            };
            assert_eq!(e.bounds().is_ok(), url == long, "{url:?}");
        }
        for url in [
            "http://10.0.0.1:11180/origin/v1/",
            "http://[fd00::7]/x",
            "https://a.b",
        ] {
            assert!(is_plain_url(url, 100, &["http", "https"]), "{url:?}");
            assert_eq!(is_plain_url(url, 100, &["https"]), url.starts_with("https"));
        }
        // an `@` past the host is no user name
        assert!(is_plain_url("https://a.b/@c?d=e@f", 100, &["https"]));
    }

    #[test]
    fn only_the_home_hub_and_the_followed_are_listed() {
        let (home, followed, stranger) = (key(1), key(2), key(3));
        let id = |k: &Keyset| k.node_id();
        let dir = tempfile::tempdir().unwrap();
        let store = Catalogues::new(dir.path());
        let trust = Trust::new(Some(id(&home)), vec![id(&followed), id(&home)]);
        for k in [&home, &followed] {
            let text = header(k, 5);
            let c = Catalogue::offered(&trust, &id(k), text.as_bytes(), &sign(k, text.as_bytes()));
            store.keep(&c.unwrap(), None).unwrap();
        }
        let text = header(&stranger, 5);
        let signature = sign(&stranger, text.as_bytes());
        let offered = |trust, bytes| Catalogue::offered(trust, &id(&stranger), bytes, &signature);
        assert_eq!(offered(&trust, text.as_bytes()), Err(E::UntrustedPublisher));
        // asked before anything of it is read
        let large = vec![0; CATALOGUE_MAX_BYTES + 1];
        assert_eq!(offered(&trust, &large), Err(E::UntrustedPublisher));
        assert_eq!(
            Trust::default().check(&id(&home)),
            Err(E::UntrustedPublisher)
        );

        // held from the time it was followed: kept, not listed
        store.keep(&catalogue(&stranger, 5, ""), None).unwrap();
        let listed = |trust: &Trust| -> Vec<_> {
            let line = |l: Listed| (l.publisher, l.home, l.catalogue.unwrap().map(|c| c.seq()));
            store.listed(trust).map(line).collect()
        };
        assert_eq!(
            listed(&trust),
            [(id(&home), true, Some(5)), (id(&followed), false, Some(5))]
        );
        assert_eq!(listed(&Trust::default()), []);
        let next = Trust::new(None, vec![id(&stranger), key(4).node_id()]);
        assert_eq!(
            listed(&next),
            [
                (id(&stranger), false, Some(5)),
                (key(4).node_id(), false, None)
            ]
        );
    }

    /// The names in the catalogue directory, but for the publishers' ids.
    fn names(store: &Catalogues) -> Vec<String> {
        let dir = std::fs::read_dir(&store.dir).unwrap();
        let mut names: Vec<_> = dir
            .map(|e| e.unwrap().file_name().into_string().unwrap()[64..].to_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_lower_seq_and_the_same_seq_over_other_bytes_are_refused() {
        let (k, dir) = (key(7), tempfile::tempdir().unwrap());
        let store = Catalogues::new(dir.path());
        let id = k.node_id();
        assert_eq!(store.held(&id), Ok(None));
        assert!(!dir.path().join("origin").exists());

        let held = catalogue(&k, 5, &table("seq", Some(5.into())));
        assert_eq!(store.standing(&held), Ok(Standing::Newer));
        assert_eq!(store.keep(&held, None), Ok(Standing::Newer));
        assert_eq!(store.held(&id), Ok(Some(held.clone())));
        assert_eq!(names(&store), [".toml", ".toml.sig"]);
        let stamp = |n: usize| {
            let m = std::fs::metadata(&store.names(&id)[n]).unwrap();
            (m.ino(), m.ctime_nsec(), m.mode() & 0o777)
        };
        let before = [stamp(0), stamp(1)];
        assert_eq!((before[0].2, before[1].2), (0o644, 0o644));

        for (seq, more, refusal) in [
            (
                4,
                "",
                Err(E::Older {
                    held: 5,
                    offered: 4,
                }),
            ),
            (
                0,
                "",
                Err(E::Older {
                    held: 5,
                    offered: 0,
                }),
            ),
            (5, "", Err(E::SameSeq(5))),
            (5, "# the same entries\n", Err(E::SameSeq(5))),
        ] {
            let c = catalogue(&k, seq, more);
            assert_eq!(store.standing(&c), refusal);
            assert_eq!(store.keep(&c, Some("https://a.b/")), refusal);
        }
        assert_eq!(store.keep(&held, None), Ok(Standing::Held));
        assert_eq!([stamp(0), stamp(1)], before, "nothing was written");
        assert_eq!(store.held(&id), Ok(Some(held)));

        // a restart reads the same, and a higher one replaces it
        let store = Catalogues::new(dir.path());
        assert_eq!(
            store.keep(&catalogue(&k, 4, ""), None),
            Err(E::Older {
                held: 5,
                offered: 4
            })
        );
        let newer = catalogue(&k, 700, "");
        assert_eq!(store.keep(&newer, None), Ok(Standing::Newer));
        assert_eq!(store.held(&id), Ok(Some(newer)));
        assert_eq!(names(&store), [".toml", ".toml.sig"]);
    }

    #[test]
    fn a_publisher_with_a_new_key_is_another_publisher() {
        let (old, new) = (key(7), key(8));
        let dir = tempfile::tempdir().unwrap();
        let store = Catalogues::new(dir.path());
        let trust = Trust::new(None, vec![old.node_id()]);
        let kept = catalogue(&old, 5, "");
        store.keep(&kept, None).unwrap();

        // under the old name the new key's signature is none, under its own it is not followed
        let text = header(&old, 6);
        let as_old = sign(&new, text.as_bytes());
        assert_eq!(
            Catalogue::offered(&trust, &old.node_id(), text.as_bytes(), &as_old),
            Err(E::BadSignature)
        );
        let text = header(&new, 6);
        let as_new = sign(&new, text.as_bytes());
        let offered = |t: &Trust| Catalogue::offered(t, &new.node_id(), text.as_bytes(), &as_new);
        assert_eq!(offered(&trust), Err(E::UntrustedPublisher));

        // once followed it starts from its own counter, and the old one's stands
        let both = Trust::new(None, vec![old.node_id(), new.node_id()]);
        offered(&both).unwrap();
        store.keep(&catalogue(&new, 1, ""), None).unwrap();
        assert_eq!(store.held(&old.node_id()), Ok(Some(kept)));
        let held = store.held(&new.node_id()).unwrap().unwrap();
        assert_eq!((held.publisher(), held.seq()), (&new.node_id(), 1));
    }

    /// Any mix of an old pair's and a new one's files is read as the newest whole one. What a cut
    /// between two steps of a keep leaves, whichever renames reached the disk, is one of [`LEFT`]:
    /// there the next keep, too, starts from the newest.
    #[test]
    fn a_crash_at_any_step_leaves_the_old_or_the_new_whole() {
        /// `.toml`, `.toml.new`, `.toml.sig`, `.toml.sig.new`: the old pair's (`o`), the new one's
        /// (`n`) or none; over an old pair, then for a first one.
        const LEFT: [&str; 9] = [
            "ono-", "onon", "onn-", "n-on", "n-n-", "-n--", "-n-n", "-nn-", "n--n",
        ];
        let k = key(7);
        let (id, old, new) = (
            k.node_id(),
            catalogue(&k, 5, ""),
            catalogue(&k, 6, "# new\n"),
        );
        let mixes = (0..81).map(|n| [n / 27, n / 9 % 3, n / 3 % 3, n % 3].map(|d| b"-on"[d]));
        for mix in mixes {
            let state = std::str::from_utf8(&mix).unwrap().to_owned();
            let dir = tempfile::tempdir().unwrap();
            let store = Catalogues::new(dir.path());
            std::fs::create_dir_all(&store.dir).unwrap();
            let [toml, sig] = store.names(&id);
            let to = [toml.clone(), staged(&toml), sig.clone(), staged(&sig)];
            for (n, path) in to.iter().enumerate() {
                let c = match mix[n] {
                    b'o' => &old,
                    b'n' => &new,
                    _ => continue,
                };
                let bytes = if n < 2 { c.bytes() } else { c.signature() };
                std::fs::write(path, bytes).unwrap();
            }
            let whole = |c| mix[..2].contains(&c) && mix[2..].contains(&c);
            let expected = match (whole(b'n'), whole(b'o')) {
                (true, _) => Some(&new),
                (_, true) => Some(&old),
                _ => None,
            };
            assert_eq!(store.held(&id).unwrap().as_ref(), expected, "{state}");
            if !LEFT.contains(&state.as_str()) {
                continue;
            }

            let Some(expected) = expected else {
                assert_eq!(store.keep(&old, None), Ok(Standing::Newer), "{state}");
                assert_eq!(store.held(&id).unwrap().as_ref(), Some(&old), "{state}");
                continue;
            };
            assert_eq!(store.keep(expected, None), Ok(Standing::Held), "{state}");
            assert_eq!(std::fs::read(&toml).unwrap(), expected.bytes(), "{state}");
            assert_eq!(std::fs::read(&sig).unwrap(), expected.signature());
            let next = catalogue(&k, 7, "");
            assert_eq!(store.keep(&next, None), Ok(Standing::Newer), "{state}");
            assert_eq!(names(&store), [".toml", ".toml.sig"], "{state}");
            assert_eq!(store.held(&id), Ok(Some(next)));
        }
    }

    #[test]
    fn a_keep_that_fails_leaves_a_whole_catalogue() {
        let k = key(7);
        let (id, old, new) = (k.node_id(), catalogue(&k, 5, ""), catalogue(&k, 6, ""));
        // what cannot be written over, and which of the two is held then
        for (blocked, held) in [
            (".toml.new", &old),
            (".toml.sig.new", &old),
            (".toml", &new),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = Catalogues::new(dir.path());
            store.keep(&old, Some("https://a.b/")).unwrap();
            let path = store.dir.join(hex(&id) + blocked);
            let _ = std::fs::remove_file(&path);
            std::fs::create_dir_all(path.join("x")).unwrap();
            assert!(matches!(store.keep(&new, None), Err(E::Io(_))), "{blocked}");
            assert_eq!(
                store.held(&id).as_ref(),
                Ok(&Some(held.clone())),
                "{blocked}"
            );
            // the listing does not say the new one came from where the old one was seen
            let trust = Trust::new(Some(id), Vec::new());
            let sources: Vec<_> = store.listed(&trust).map(|l| l.source).collect();
            let old_source = (*held == old).then(|| "https://a.b/".to_owned());
            assert_eq!(sources, [old_source], "{blocked}");
            std::fs::remove_dir_all(&path).unwrap();
            store.keep(&new, None).unwrap();
            assert_eq!(store.held(&id), Ok(Some(new.clone())));
            assert_eq!(names(&store), [".source", ".toml", ".toml.sig"]);
        }
    }

    type Damage = fn(&Path);

    #[test]
    fn damaged_files_hold_nothing_and_unreadable_ones_conclude_nothing() {
        let k = key(7);
        let (id, old, new) = (k.node_id(), catalogue(&k, 5, ""), catalogue(&k, 6, ""));
        let damage: [(&str, Damage); 5] = [
            ("changed", |p| std::fs::write(p, "schema = 1").unwrap()),
            ("empty", |p| std::fs::write(p, "").unwrap()),
            ("over its size", |p| {
                let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                f.set_len(1 << 40).unwrap();
            }),
            ("gone", |p| std::fs::remove_file(p).unwrap()),
            ("a link to a good one", |p| {
                let aside = p.with_extension("aside");
                std::fs::rename(p, &aside).unwrap();
                symlink(aside, p).unwrap();
            }),
        ];
        for (what, damage) in damage {
            for n in 0..2 {
                let dir = tempfile::tempdir().unwrap();
                let store = Catalogues::new(dir.path());
                store.keep(&new, None).unwrap();
                damage(&store.names(&id)[n]);
                assert_eq!(store.held(&id), Ok(None), "{what} {n}");
                assert_eq!(store.keep(&old, None), Ok(Standing::Newer), "{what} {n}");
                assert_eq!(store.held(&id), Ok(Some(old.clone())), "{what} {n}");
            }
        }

        // no answer about the files (here: no directory) is not "none held"
        let dir = tempfile::tempdir().unwrap();
        let store = Catalogues::new(dir.path());
        std::fs::create_dir(dir.path().join("origin")).unwrap();
        std::fs::write(&store.dir, "").unwrap();
        assert!(matches!(store.held(&id), Err(E::Io(_))));
        assert!(matches!(store.standing(&new), Err(E::Io(_))));
        assert!(matches!(store.keep(&new, None), Err(E::Io(_))));
        let trust = Trust::new(Some(id), Vec::new());
        assert!(store
            .listed(&trust)
            .all(|l| matches!(l.catalogue, Err(E::Io(_)))));
    }

    #[test]
    fn a_catalogue_a_later_release_kept_still_holds_its_seq() {
        let (k, dir) = (key(7), tempfile::tempdir().unwrap());
        let (id, store) = (k.node_id(), Catalogues::new(dir.path()));
        let later = header(&k, 8).replace("schema = 1", "schema = 2") + "new = true\n";
        std::fs::create_dir_all(&store.dir).unwrap();
        let [toml, sig] = store.names(&id);
        std::fs::write(toml, &later).unwrap();
        std::fs::write(sig, sign(&k, later.as_bytes())).unwrap();

        assert_eq!(store.held(&id), Err(E::Schema));
        assert_eq!(
            store.keep(&catalogue(&k, 7, ""), None),
            Err(E::Older {
                held: 8,
                offered: 7
            })
        );
        assert_eq!(store.keep(&catalogue(&k, 8, ""), None), Err(E::SameSeq(8)));
        let next = catalogue(&k, 9, "");
        store.keep(&next, None).unwrap();
        assert_eq!(store.held(&id), Ok(Some(next)));

        // nor do entries beyond this release's counts, or no TOML to it, hide the seq
        let deep = format!("[entry]\na = {}", "[".repeat(50));
        for (more, error) in [
            ("[[entry]]\n".repeat(MAX_ENTRIES + 1), E::TooManyEntries),
            (deep, E::TooDeep),
            ("[entry]\na = new".into(), E::NotToml { line: 5 }),
        ] {
            let later = header(&k, 20) + &more;
            let [toml, sig] = store.names(&id);
            std::fs::write(toml, &later).unwrap();
            std::fs::write(sig, sign(&k, later.as_bytes())).unwrap();
            assert_eq!(store.held(&id), Err(error));
            let older = E::Older {
                held: 20,
                offered: 19,
            };
            assert_eq!(store.keep(&catalogue(&k, 19, ""), None), Err(older));
        }
    }

    #[test]
    fn the_seq_is_read_from_the_files_own_keys_wherever_it_stands() {
        for (text, seq) in [
            ("seq = 7", Some(7)),
            ("a = 1\nseq = 7\n[[entry]]\nseq = 8", Some(7)),
            ("seq = 7\n[entry]\nseq = 8", Some(7)),
            ("entry = [[\n[1],\n[2]], {a = [\n1]}]\nseq = 7\n", Some(7)),
            ("a = \"\"\"\n[[entry]]\n\"\"\"\n#[a]\nseq = 7\n", Some(7)),
            ("'a' = '['\n\"]\" = 1\r\n  seq = 7\r\n  [ a ]\r\n", Some(7)),
            ("[[entry]]\nseq = 8", None),
            ("[a]\nseq = 8", None),
            ("a = [\n1]\n[a.b]\nseq = 8", None),
            ("seq = -1", None),
            ("seq = \"7\"", None),
            ("seq = 7\nseq = 8", None),
            ("]\nseq = 7", None),
            ("", None),
        ] {
            assert_eq!(seq_alone(text.as_bytes()), seq, "{text}");
        }
        assert_eq!(seq_alone(FIXTURE.as_bytes()), Some(42));
    }

    #[test]
    fn the_newest_seen_names_its_source_and_never_a_password() {
        let (k, dir) = (key(7), tempfile::tempdir().unwrap());
        let store = Catalogues::new(dir.path());
        let trust = Trust::new(Some(k.node_id()), Vec::new());
        let seen = || {
            let line = store.listed(&trust).next().unwrap();
            (line.catalogue.unwrap().map(|c| c.seq()), line.source)
        };
        let (hub, mirror) = (
            "http://10.0.0.1:11180/origin/v1/",
            "https://mirror.example/o",
        );
        let long = format!("https://a.b/{}", "x".repeat(MAX_SOURCE_URL));
        for source in [
            "https://user:password@a.b/",
            "http://user@10.0.0.1/",
            "",
            "/srv",
            &long,
        ] {
            assert_eq!(
                store.keep(&catalogue(&k, 5, ""), Some(source)),
                Err(E::Source)
            );
        }
        assert_eq!(seen(), (None, None));
        assert!(!store.dir.exists());

        store.keep(&catalogue(&k, 5, ""), Some(hub)).unwrap();
        assert_eq!(seen(), (Some(5), Some(hub.into())));
        // a stale mirror is not where the newest was seen, a mirror of the same one is
        store.keep(&catalogue(&k, 4, ""), Some(mirror)).unwrap_err();
        assert_eq!(seen(), (Some(5), Some(hub.into())));
        store.keep(&catalogue(&k, 5, ""), Some(mirror)).unwrap();
        assert_eq!(seen(), (Some(5), Some(mirror.into())));
        store.keep(&catalogue(&k, 5, ""), None).unwrap();
        assert_eq!(seen(), (Some(5), Some(mirror.into())));
        // one only imported has none
        store.keep(&catalogue(&k, 6, ""), None).unwrap();
        assert_eq!(seen(), (Some(6), None));
    }

    #[test]
    fn a_restart_forgets_no_source_and_a_check_writes_one_only_once() {
        let (k, dir) = (key(7), tempfile::tempdir().unwrap());
        let trust = Trust::new(Some(k.node_id()), Vec::new());
        // each a new process: nothing of it is in memory
        let store = || Catalogues::new(dir.path());
        let seen = || {
            let line = store().listed(&trust).next().unwrap();
            (line.catalogue.unwrap().map(|c| c.seq()), line.source)
        };
        let (hub, mirror) = ("http://10.0.0.1:11180/origin/v1/", "https://mirror.example");
        let (c5, c6) = (catalogue(&k, 5, ""), catalogue(&k, 6, ""));
        store().keep(&c5, Some(hub)).unwrap();
        assert_eq!(seen(), (Some(5), Some(hub.into())));
        let file = store().source_file(&k.node_id());
        let stamp = || {
            let m = std::fs::metadata(&file).unwrap();
            (m.ino(), m.ctime_nsec(), m.mode() & 0o777)
        };
        let before = stamp();
        assert_eq!(before.2, 0o600);
        for source in [mirror, hub, mirror] {
            store().keep(&c5, Some(source)).unwrap();
        }
        assert_eq!(stamp(), before, "nothing was written");

        // the old one's says nothing of a new one, seen nowhere until it is
        store().keep(&c6, None).unwrap();
        assert_eq!(seen(), (Some(6), None));
        store().keep(&c6, Some(mirror)).unwrap();
        assert_eq!(seen(), (Some(6), Some(mirror.into())));

        // what is no source of this one is not shown, and is written anew when it is seen again
        let long = format!("6 https://a.b/{}", "x".repeat(MAX_SOURCE_URL));
        for bad in [
            "",
            "6",
            "6 ",
            "5 https://a.b/",
            "6 https://u:p@a.b/",
            "6 /srv",
            &long,
        ] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(seen(), (Some(6), None), "{bad}");
            store().keep(&c6, Some(hub)).unwrap();
            assert_eq!(seen(), (Some(6), Some(hub.into())), "{bad}");
        }
        std::fs::remove_file(&file).unwrap();
        symlink(dir.path().join("elsewhere"), &file).unwrap();
        assert_eq!(seen(), (Some(6), None));
    }

    #[test]
    fn a_keep_removes_what_a_kill_left_of_earlier_ones() {
        let (k, dir) = (key(7), tempfile::tempdir().unwrap());
        let store = Catalogues::new(dir.path());
        let held = catalogue(&k, 5, "");
        store.keep(&held, None).unwrap();
        let (this, other) = (hex(&k.node_id()), hex(&key(8).node_id()));
        // as `util::fs::atomic_write` names them, of this publisher and of one no longer followed
        for left in [
            format!(".{this}.toml.new.tmp-1-0"),
            format!(".{this}.toml.sig.new.tmp-22-3"),
            format!(".{this}.source.tmp-1-7"),
            format!(".{other}.toml.new.tmp-1-0"),
        ] {
            std::fs::write(store.dir.join(left), "x").unwrap();
        }
        let names = || {
            let dir = std::fs::read_dir(&store.dir).unwrap();
            let names = dir.map(|e| e.unwrap().file_name().into_string().unwrap());
            names.collect::<BTreeSet<_>>()
        };
        store.keep(&catalogue(&key(8), 1, ""), None).unwrap();
        let mut whole = BTreeSet::from([
            format!("{this}.toml"),
            format!("{this}.toml.sig"),
            format!("{other}.toml"),
            format!("{other}.toml.sig"),
        ]);
        assert_eq!(names(), whole);
        // a keep that writes the source alone, too
        std::fs::write(store.dir.join(format!(".{this}.source.tmp-1-8")), "x").unwrap();
        store.keep(&held, Some("https://a.b/")).unwrap();
        whole.insert(format!("{this}.source"));
        assert_eq!(names(), whole);
    }

    #[test]
    fn no_error_quotes_the_catalogue() {
        let secret = "s3cret";
        for text in [
            with(format!("{secret} = 1")),
            with(format!("{secret} {secret}")),
            with(format!("[[entry]]\nkind = \"zim\"\n{secret} = 1")),
            with(table("id", Some(format!("{secret}/").into()))),
        ] {
            let e = read_signed(&text).unwrap_err();
            assert!(!format!("{e} {e:?}").contains(secret), "{e:?}");
        }
        let c = read_signed(&with(table("name", Some(secret.into())))).unwrap();
        assert!(!format!("{c:?}").contains(secret));
    }
}
