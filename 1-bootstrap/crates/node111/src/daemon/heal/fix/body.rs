//! Layer 9 (§10.1 who signs; §10.2 the two tags; §11.1 the `fix/v1` body; §11.2 the `PATCH`
//! payload; §19 hard rule 6; R13), row D7: the fix artefact, its two signed inputs and its wire.
//!
//! **The body (§11.1).** UTF-8 JSON of at most [`MAX_BODY`] bytes, signed as its exact bytes and
//! never re-serialised: [`FixBody`] keeps the bytes it was parsed from, and every hash, signature
//! and payload is taken over those bytes. The parse is strict, in this order, the size before
//! anything is read: at most 4,096 B, UTF-8, JSON with no key twice in any object at any depth
//! (checked before any field is read, `params` included), an object whose `schema` is a number;
//! `schema` 1 then parses whole, every object `deny_unknown_fields`, read from an object only
//! (never the array form serde would also take for a struct), every field present (`epoch` and
//! `attachment` are `null` or a value, never absent):
//!
//! `{schema: 1, author, author_seq, epoch|null, class: "typed"|"code"|"kb", applies_to:
//! {category, layers_run, release, components}, incident: {fingerprint, cause_id ≤ 24, diagnosis ≤
//! 512 B}, actions: [Action], evidence: {probe, result, before_hash, after_hash, reverted: false},
//! not_verified: [string], attachment: {kind: "diff", bytes, blake3}|null}`
//!
//! `author` is a NodeId in 64 lowercase hex; `incident` is exactly its three fields (R13), its
//! `fingerprint` a row of the compiled vocabulary (`heal::incident::Fingerprint`) and its
//! `cause_id` a cause id of §6.2; `actions` parse into row D4's [`Action`]; no string a human reads
//! holds a character [`misleads`] names. A `schema` above 1
//! parses as [`Parsed::NeedsLaterRelease`] with nothing else read; so does a schema-1 body of class
//! `code` or `kb`, or with an attachment (§11.4 step 4: never applied, never rendered as a diff).
//! Only `class: "typed"` with `attachment: null` is [`Parsed::Typed`], and only that is built
//! ([`NewFix::build`]).
//!
//! **`fix_id` (§10.2)** = BLAKE3-256 of the body bytes ([`FixId::of`]).
//!
//! **The signed inputs (§10.2), each `tag ‖ msg` through `Keyset::sign_with_tag`:**
//! - `111/fix/v1` ‖ `body_len` (u32 LE) ‖ body ‖ `attachment_hash` (32): BLAKE3-256 of the
//!   attachment, or 32 zero bytes; v1 builds none, so 32 zero bytes ([`NO_ATTACHMENT`]);
//! - `111/fix-vouch/v1` ‖ voucher (32) ‖ `fix_id` (32) ‖ kind (1) ‖ `voucher_seq` (u64 LE): kinds 3
//!   `accepted` and 4 `reverted` are built ([`VouchKind`] has no other); 1 and 2 are reserved and
//!   refused, as is every other kind.
//!
//! **No signing oracle (§10.1, §19 hard rule 6).** The signer is the caller's (node111's
//! `sign(tag, msg)`, `Keyset::sign_with_tag` behind `IdentitySealer`, `N/fabric/sealer.rs`); this
//! module hands it only bytes it built: an [`OwnBody`], which exists only from [`NewFix::build`]
//! over typed fields, and a [`Vouch`]'s fixed-width fields. A body parsed from bytes is never an
//! `OwnBody`. Each signature is verified under the node the bytes name before it is returned, so a
//! signer that is not the body's author (or the vouch's voucher) yields an error, never a payload.
//! Verification is id111's `verify_strict_tagged` (`ID/keyset.rs`) under the author NodeId the body
//! names; id111 gains no code (the A14 precedent).
//!
//! **The `PATCH` payload (§11.2).** One type byte, then `0x01` fix: `body_len` (u32 LE) ‖ body ‖
//! `att_len` (u32 LE) ‖ attachment ‖ `sig` (64), `att_len` 0 and no attachment in v1; or `0x02`
//! vouch: `fix_id` (32) ‖ `kind` (1) ‖ `voucher_seq` (u64 LE) ‖ `sig` (64), [`VOUCH_LEN`] = 105 B
//! (106 with its type byte), the voucher being the frame's authenticated sender. Every length is
//! checked against the bytes before a slice is taken, and the whole payload against one frame
//! (`MAX_PACKET_LEN`, `M/envelope.rs`).
//!
//! **The two-hash attachment rule (§11.1), written as its refusal.** An attachment whose BLAKE3
//! differs from the body's `attachment.blake3` (or a body that names none, or bytes the body names
//! that are absent) is dropped ([`FixError::AttachmentHash`]); one whose BLAKE3 differs from the
//! signed `attachment_hash` fails the signature ([`FixError::BadSignature`]): the receiver puts the
//! attachment's own BLAKE3 into the signed input it reconstructs.
//!
//! Known-answer vectors: `9-evolution/verify/vectors/fix-v1.json`, written by
//! `tests/heal_fix.rs` from fixed test keys and drift-gated there.
//!
//! Static parsing, building and the signature checks only (§1 rule 1): nothing here is opened,
//! sent, stored, spawned or scheduled; the sender (rows D36, D39) and the consumer (rows D37, D39)
//! call it. An error is logged as its `Display`: a rule, a field's name, a position or a length,
//! never a byte of the body or the payload.

#![warn(dead_code)] // over the T0 modules' `allow`: an unused private check here is reported

use crate::calver::Calver;
use crate::daemon::components::manifest::is_component_id;
use crate::daemon::fabric::json::{hex as node_hex, parse_node_id};
use crate::daemon::heal::action::Action;
use crate::daemon::heal::incident::Fingerprint;
use crate::daemon::heal::playbook::grammar::MAX_CAUSE_ID;
use crate::install::categorize::Category;
use id111::keyset::{verify_strict_tagged, NodeId};
use mesh111::envelope::MAX_PACKET_LEN;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt;
use std::marker::PhantomData;

// ---------------------------------------------------------------- constants (§10.2, §11.1, §11.2)

/// The fix tag (§10.2), the signed input's first bytes.
pub const FIX_TAG: &[u8] = b"111/fix/v1";
/// The vouch tag (§10.2).
pub const VOUCH_TAG: &[u8] = b"111/fix-vouch/v1";
/// The body's bound in bytes (§11.1), checked before the parse.
pub const MAX_BODY: usize = 4096;
/// The schema this release reads (§11.1).
pub const SCHEMA: u64 = 1;
/// `attachment_hash` with no attachment (§10.2): v1 carries none, so this is always signed.
pub const NO_ATTACHMENT: [u8; 32] = [0u8; 32];
/// The `PATCH` payload's type byte of a fix (§11.2).
pub const PAYLOAD_FIX: u8 = 0x01;
/// The `PATCH` payload's type byte of a vouch (§11.2).
pub const PAYLOAD_VOUCH: u8 = 0x02;
/// A vouch payload after its type byte: `fix_id` 32 ‖ `kind` 1 ‖ `voucher_seq` 8 ‖ `sig` 64
/// (§11.2).
pub const VOUCH_LEN: usize = 32 + 1 + 8 + 64;
/// The vouch's signed bytes after its tag: voucher 32 ‖ `fix_id` 32 ‖ kind 1 ‖ `voucher_seq` 8.
pub const VOUCH_INPUT_LEN: usize = 32 + 32 + 1 + 8;
/// `incident.diagnosis` at most (bytes; §11.1): the cause's one-line text.
pub const MAX_DIAGNOSIS: usize = 512;
/// The most actions of one fix (the bound chosen where §11.1 is silent; the body's 4,096 B bound
/// is the real one).
pub const MAX_ACTIONS: usize = 8;
/// The most `not_verified` lines (chosen where §11.1 is silent).
pub const MAX_NOT_VERIFIED: usize = 8;
/// A `not_verified` line at most (bytes; chosen where §11.1 is silent).
pub const MAX_NOTE: usize = 256;
/// The most `applies_to.components` (chosen where §11.1 is silent).
pub const MAX_COMPONENTS: usize = 32;
/// A probe's name and result at most (bytes; §18.4 `Attempt.probe`'s bound, `heal::incident`).
pub const MAX_PROBE: usize = 64;
/// The one attachment kind §11.1 names (no v1 body carries one).
pub const ATTACHMENT_DIFF: &str = "diff";

/// The six categories by their contract names (`API` `NodeInfo.category`).
const CATEGORIES: [(&str, Category); 6] = [
    ("Relay1", Category::Relay1),
    ("Node2A", Category::Node2A),
    ("Node2B", Category::Node2B),
    ("Bridge3", Category::Bridge3),
    ("Hub4A", Category::Hub4A),
    ("Hub4B", Category::Hub4B),
];

// ---------------------------------------------------------------- errors

/// Why bytes were refused. `Display` is the log's form: a rule, a field's name, a position or a
/// length (a peer's `body_len` can be the length of [`FixError::TooLarge`]), and no byte of the body
/// or the payload. The peer's own `schema`, type byte and kind stand in the variants, and so in
/// `Debug` alone. Every refusal is §11.4's "dropped and counted" for the consumer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixError {
    /// An empty body.
    Empty,
    /// A body over [`MAX_BODY`] bytes, refused before it is read (§11.1).
    TooLarge(usize),
    /// A body that is not UTF-8 (§11.1).
    NotUtf8,
    /// Not JSON, or JSON of another shape (an array for an object, a string for a number):
    /// serde_json's category and position.
    Json {
        category: &'static str,
        line: usize,
        column: usize,
    },
    /// A key twice in one object, at any depth, found before any field is read (§11.1).
    DuplicateKey,
    /// A field the schema does not name (§11.1).
    UnknownField,
    /// A field the schema names is absent (R13: an `incident` without `cause_id`).
    MissingField,
    /// `schema` 0: no release wrote it (a later schema is parked, never refused).
    Schema(u64),
    /// A field outside its type or bound; names the field.
    Invalid(&'static str),
    /// A payload over one frame (`MAX_PACKET_LEN`).
    PayloadTooLarge(usize),
    /// A payload type byte other than `0x01` and `0x02` (§11.2).
    PayloadType(u8),
    /// A payload shorter or longer than its lengths say (§11.2).
    PayloadLength,
    /// A vouch kind other than 3 and 4: 1 and 2 are reserved and never sent in v1, the rest unknown
    /// (§10.2).
    VouchKind(u8),
    /// The attachment's BLAKE3 differs from the body's `attachment.blake3`, or one of the two is
    /// absent (§11.1's two-hash rule).
    AttachmentHash,
    /// The signature does not verify under the node the bytes name (§10.2).
    BadSignature,
    /// A signature the caller's signer made does not verify under the author the body names, or
    /// the voucher the vouch names: the signer holds another key (§10.1).
    NotTheSigner,
}

impl fmt::Display for FixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FixError::Empty => f.write_str("an empty fix body"),
            FixError::TooLarge(n) => write!(f, "a fix body of {n} bytes, over {MAX_BODY}"),
            FixError::NotUtf8 => f.write_str("a fix body that is not UTF-8"),
            FixError::Json {
                category,
                line,
                column,
            } => write!(
                f,
                "a fix body that does not parse ({category} at {line}:{column})"
            ),
            FixError::DuplicateKey => f.write_str("a fix body with a key twice in one object"),
            FixError::UnknownField => f.write_str("a fix body with a field fix/v1 does not name"),
            FixError::MissingField => f.write_str("a fix body without a field fix/v1 names"),
            FixError::Schema(_) => f.write_str("a fix body of a schema no release wrote"),
            FixError::Invalid(field) => {
                write!(f, "a fix body whose `{field}` is out of bounds (§11.1)")
            }
            FixError::PayloadTooLarge(n) => write!(f, "a PATCH payload of {n} bytes, over a frame"),
            FixError::PayloadType(_) => {
                f.write_str("a PATCH payload that is neither a fix nor a vouch (§11.2)")
            }
            FixError::PayloadLength => f.write_str("a PATCH payload whose lengths disagree"),
            FixError::VouchKind(_) => f.write_str("a vouch of a kind v1 does not take (§10.2)"),
            FixError::AttachmentHash => {
                f.write_str("an attachment whose BLAKE3 is not the body's (§11.1)")
            }
            FixError::BadSignature => f.write_str("a signature that does not verify"),
            FixError::NotTheSigner => {
                f.write_str("the signer's key is not the node the signed bytes name")
            }
        }
    }
}

impl std::error::Error for FixError {}

/// A serde_json error as a refusal: the rule it names, or its category and position (never its
/// message, which can quote the bytes).
fn classify(e: &serde_json::Error) -> FixError {
    let text = e.to_string();
    if text.starts_with("unknown field") {
        FixError::UnknownField
    } else if text.starts_with("missing field") {
        FixError::MissingField
    } else if text.starts_with("duplicate field") {
        FixError::DuplicateKey
    } else {
        FixError::Json {
            category: match e.classify() {
                serde_json::error::Category::Io => "io",
                serde_json::error::Category::Syntax => "syntax",
                serde_json::error::Category::Data => "data",
                serde_json::error::Category::Eof => "eof",
            },
            line: e.line(),
            column: e.column(),
        }
    }
}

// ---------------------------------------------------------------- hex and the fix id

const DIGITS: &[u8; 16] = b"0123456789abcdef";

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// 64 lowercase hex digits as 32 bytes; anything else (upper case included) is `None`.
fn unhex32(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (nibble(b[2 * i])? << 4) | nibble(b[2 * i + 1])?;
    }
    Some(out)
}

/// A length bounded by construction (a body ≤ 4,096 B, an attachment within one frame) as u32 LE.
fn le32(n: usize) -> [u8; 4] {
    u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes()
}

/// `fix_id` (§10.2): BLAKE3-256 of the body bytes; `Fix.id` is its 64 hex (§18.4).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FixId([u8; 32]);

impl FixId {
    /// The id of these exact body bytes.
    pub fn of(body: &[u8]) -> FixId {
        FixId(*blake3::hash(body).as_bytes())
    }

    /// The 32 bytes (a vouch's `fix_id`).
    pub fn from_bytes(bytes: [u8; 32]) -> FixId {
        FixId(bytes)
    }

    /// The 32 bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 64 lowercase hex digits.
    pub fn to_hex(&self) -> String {
        hex(&self.0)
    }

    /// The id from 64 lowercase hex digits.
    pub fn from_hex(s: &str) -> Option<FixId> {
        unhex32(s).map(FixId)
    }
}

impl fmt::Debug for FixId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FixId({})", self.to_hex())
    }
}

impl fmt::Display for FixId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for FixId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for FixId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        FixId::from_hex(&s).ok_or_else(|| de::Error::custom("a fix id is 64 lowercase hex"))
    }
}

// ---------------------------------------------------------------- the strict reader (§11.1)

/// The pre-pass: walks every value, refusing a key twice in one object at any depth (a key
/// compared after unescaping, so `"a"` and `"\u0061"` are one key). It runs before any field is
/// read, so no later reader ever sees a second value for a key (serde_json's `Value` keeps the
/// last one: `params` would).
#[derive(Clone, Copy)]
struct Walk<'a> {
    dup: &'a Cell<bool>,
}

impl<'de> DeserializeSeed<'de> for Walk<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Walk<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON")
    }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(self)?.is_some() {}
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut keys = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                self.dup.set(true);
                return Err(de::Error::custom("a key twice"));
            }
            map.next_value_seed(self)?;
        }
        Ok(())
    }
}

/// Valid JSON with no key twice in any object (§11.1), and nothing after the value.
fn no_duplicates(bytes: &[u8]) -> Result<(), FixError> {
    let dup = Cell::new(false);
    let mut d = serde_json::Deserializer::from_slice(bytes);
    let walked = Walk { dup: &dup }
        .deserialize(&mut d)
        .and_then(|()| d.end());
    match walked {
        Ok(()) => Ok(()),
        Err(_) if dup.get() => Err(FixError::DuplicateKey),
        Err(e) => Err(classify(&e)),
    }
}

/// `T` read from a JSON object only: serde's struct derive also takes an array, its fields in
/// order, which is not the body's form.
struct Obj<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Obj<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct OneObject<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for OneObject<T> {
            type Value = T;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map))
            }
        }
        d.deserialize_map(OneObject(PhantomData)).map(Obj)
    }
}

/// `null` or a value, never absent: serde's derive reads an absent `Option` as `None`, while a
/// field read through `deserialize_with` is required.
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(d)
}

/// The one field read before the schema is known.
#[derive(Deserialize)]
struct Head {
    schema: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    schema: u64,
    author: String,
    author_seq: u64,
    #[serde(deserialize_with = "nullable")]
    epoch: Option<u64>,
    class: String,
    applies_to: Obj<WireAppliesTo>,
    incident: Obj<WireIncident>,
    actions: Vec<Value>,
    evidence: Obj<WireEvidence>,
    not_verified: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    attachment: Option<Obj<WireAttachment>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireAppliesTo {
    category: String,
    layers_run: Vec<u64>,
    release: String,
    components: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireIncident {
    fingerprint: Obj<WireFingerprint>,
    cause_id: String,
    diagnosis: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireFingerprint {
    layer: u64,
    subject: String,
    reason_code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireEvidence {
    probe: String,
    result: String,
    before_hash: String,
    after_hash: String,
    reverted: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireAttachment {
    kind: String,
    bytes: u64,
    blake3: String,
}

// ---------------------------------------------------------------- the body's fields (§11.1)

/// `class` (§11.1): v1 builds and acts on `typed` only; `code` and `kb` are parked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Typed,
    Code,
    Kb,
}

impl Class {
    /// The body's word.
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Typed => "typed",
            Class::Code => "code",
            Class::Kb => "kb",
        }
    }
}

/// `applies_to` (§11.1; §11.4 step 5 compares it): the author's category, every layer it runs
/// (strictly ascending, 0 to 9), its release (a canonical calver, matched by equality in v1) and
/// its components (component ids, each once).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliesTo {
    pub category: Category,
    pub layers_run: Vec<u8>,
    pub release: Calver,
    pub components: Vec<String>,
}

/// `incident` (§11.1, R13): exactly `{fingerprint, cause_id, diagnosis}`: the fingerprint a row of
/// the compiled vocabulary, `cause_id` the diagnosed cause's id (≤ 24 of `[a-z0-9_]`, §6.2) by
/// which the receiver selects its peer subset, `diagnosis` that cause's one-line text (≤ 512 B).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncidentRef {
    pub fingerprint: Fingerprint,
    pub cause_id: String,
    pub diagnosis: String,
}

/// `evidence` (§11.1): the probe that passed and its result (each 1 to 64 printable ASCII, as
/// `Attempt.probe`), the target's state hashes before and after (BLAKE3-256, 64 hex); `reverted`
/// is always `false` (a fix is a kept change), so it is not a field here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub probe: String,
    pub result: String,
    pub before_hash: [u8; 32],
    pub after_hash: [u8; 32],
}

/// `attachment` (§11.1; a later release's; never built in v1): `kind` `diff`, its length and its
/// BLAKE3-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attachment {
    pub bytes: u64,
    pub blake3: [u8; 32],
}

#[derive(Debug, Clone, PartialEq)]
struct Fields {
    author: NodeId,
    author_seq: u64,
    epoch: Option<u64>,
    class: Class,
    applies_to: AppliesTo,
    incident: IncidentRef,
    actions: Vec<Action>,
    evidence: Evidence,
    not_verified: Vec<String>,
    attachment: Option<Attachment>,
}

/// 1 to `max` bytes on one line (§11.1: `diagnosis` is the cause's one-line text), no character
/// [`misleads`] names.
fn line_ok(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(misleads)
}

/// No [`misleads`] character in any string of `v`, keys included: an action's words are shown as
/// the peer's ("their words, not checked", §11.4 step 6), and row D4's type refuses control
/// characters only.
fn words_ok(v: &Value) -> bool {
    match v {
        Value::String(s) => !s.chars().any(misleads),
        Value::Array(a) => a.iter().all(words_ok),
        Value::Object(o) => o
            .iter()
            .all(|(k, v)| !k.chars().any(misleads) && words_ok(v)),
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
    }
}

/// The one rule for a peer's text (§11.4: shown preformatted; §19: it is data): a character that
/// makes a human read other text than the bytes say. The body holding one is refused, never
/// stripped, since its bytes are signed. Every string of a schema-1 body a human reads is held to
/// it (`diagnosis`, `not_verified`, `actions`; the others are ASCII words, ids and hex), so no
/// renderer or terminal has to. It is:
/// - a second line or a terminal's escape: the C0 and C1 controls (the tab and U+0085 included),
///   U+2028 and U+2029;
/// - a character drawn as nothing or that reorders its neighbours: Unicode's
///   `Default_Ignorable_Code_Point` (the bidi marks, embeddings, overrides and isolates; the
///   zero-width characters and U+FEFF; the soft hyphen, the fillers, the variation selectors and
///   the tags) and the interlinear annotation characters U+FFF9 to U+FFFB.
///
/// The joiners (U+200C, U+200D) and U+FE0F are in it, so a text spelled with them (an emoji
/// sequence, some Persian and Indic words) is refused here and by [`NewFix::build`] alike.
pub fn misleads(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{034f}'
                | '\u{061c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

/// 1 to `max` printable ASCII bytes (`heal::incident`'s word).
fn word_ok(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_graphic())
}

/// A cause id (§6.2): 1 to 24 of `[a-z0-9_]`.
fn cause_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_CAUSE_ID
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn category_of(name: &str) -> Option<Category> {
    CATEGORIES.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

fn category_name(c: Category) -> &'static str {
    CATEGORIES
        .iter()
        .find(|(_, x)| *x == c)
        .map_or("", |(n, _)| n)
}

impl Fields {
    /// Every field checked against its type and bound, naming the first that is not.
    fn check(w: Wire) -> Result<Fields, FixError> {
        use FixError::Invalid;
        if w.schema != SCHEMA {
            return Err(Invalid("schema"));
        }
        let author = parse_node_id(&w.author).ok_or(Invalid("author"))?;
        let class = match w.class.as_str() {
            "typed" => Class::Typed,
            "code" => Class::Code,
            "kb" => Class::Kb,
            _ => return Err(Invalid("class")),
        };

        let a = w.applies_to.0;
        let category = category_of(&a.category).ok_or(Invalid("applies_to.category"))?;
        let ascending = a.layers_run.windows(2).all(|p| p[0] < p[1]);
        if a.layers_run.is_empty() || !ascending || a.layers_run.iter().any(|l| *l > 9) {
            return Err(Invalid("applies_to.layers_run"));
        }
        let layers_run = a.layers_run.iter().map(|l| *l as u8).collect();
        let release = a
            .release
            .parse::<Calver>()
            .ok()
            .filter(|c| c.canonical() == a.release)
            .ok_or(Invalid("applies_to.release"))?;
        let mut seen = BTreeSet::new();
        let components_ok = a.components.len() <= MAX_COMPONENTS
            && a.components
                .iter()
                .all(|c| is_component_id(c) && seen.insert(c.as_str()));
        if !components_ok {
            return Err(Invalid("applies_to.components"));
        }

        let i = w.incident.0;
        let fp = i.fingerprint.0;
        let fingerprint = u8::try_from(fp.layer)
            .ok()
            .and_then(|layer| {
                Fingerprint::of(&fp.subject, &fp.reason_code)
                    .or_else(|| Fingerprint::component(&fp.subject, &fp.reason_code))
                    .filter(|f| f.layer() == layer)
            })
            .ok_or(Invalid("incident.fingerprint"))?;
        if !cause_ok(&i.cause_id) {
            return Err(Invalid("incident.cause_id"));
        }
        if !line_ok(&i.diagnosis, MAX_DIAGNOSIS) {
            return Err(Invalid("incident.diagnosis"));
        }

        if w.actions.len() > MAX_ACTIONS || (class == Class::Typed && w.actions.is_empty()) {
            return Err(Invalid("actions"));
        }
        if !w.actions.iter().all(words_ok) {
            return Err(Invalid("actions"));
        }
        let actions = w
            .actions
            .into_iter()
            .map(Action::deserialize)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Invalid("actions"))?;

        let e = w.evidence.0;
        if !word_ok(&e.probe, MAX_PROBE) {
            return Err(Invalid("evidence.probe"));
        }
        if !word_ok(&e.result, MAX_PROBE) {
            return Err(Invalid("evidence.result"));
        }
        let before_hash = unhex32(&e.before_hash).ok_or(Invalid("evidence.before_hash"))?;
        let after_hash = unhex32(&e.after_hash).ok_or(Invalid("evidence.after_hash"))?;
        if e.reverted {
            return Err(Invalid("evidence.reverted"));
        }

        if w.not_verified.len() > MAX_NOT_VERIFIED
            || !w.not_verified.iter().all(|n| line_ok(n, MAX_NOTE))
        {
            return Err(Invalid("not_verified"));
        }

        let attachment = match w.attachment {
            None => None,
            Some(Obj(att)) => {
                if att.kind != ATTACHMENT_DIFF || att.bytes == 0 {
                    return Err(Invalid("attachment"));
                }
                let blake3 = unhex32(&att.blake3).ok_or(Invalid("attachment.blake3"))?;
                Some(Attachment {
                    bytes: att.bytes,
                    blake3,
                })
            }
        };

        Ok(Fields {
            author,
            author_seq: w.author_seq,
            epoch: w.epoch,
            class,
            applies_to: AppliesTo {
                category,
                layers_run,
                release,
                components: a.components,
            },
            incident: IncidentRef {
                fingerprint,
                cause_id: i.cause_id,
                diagnosis: i.diagnosis,
            },
            actions,
            evidence: Evidence {
                probe: e.probe,
                result: e.result,
                before_hash,
                after_hash,
            },
            not_verified: w.not_verified,
            attachment,
        })
    }
}

// ---------------------------------------------------------------- the body (§11.1)

/// A schema-1 `fix/v1` body, strictly parsed and kept as its exact bytes (§11.1): its id, its
/// signature and its payload are taken over these bytes, never over a re-serialisation.
#[derive(Debug, Clone, PartialEq)]
pub struct FixBody {
    bytes: Box<[u8]>,
    id: FixId,
    fields: Box<Fields>,
}

/// What a body parses as (§11.1, §11.4 step 4).
#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    /// Schema 1, `class: "typed"`, `attachment: null`: the one form v1 acts on.
    Typed(FixBody),
    /// Parked "needs a later release": never applied, never rendered as a diff, no button.
    NeedsLaterRelease(Later),
}

/// Why a body is parked (§11.1, §11.4 step 4).
#[derive(Debug, Clone, PartialEq)]
pub enum Later {
    /// A `schema` above the one this release reads: nothing else of the body is read, so it has no
    /// `author` or `author_seq` here. The consumer (row D37) keeps it once per `fix_id` and
    /// authenticated frame sender, the node [`FixPayload::open`] verified it under; it never raises
    /// that node's `high_water` (§11.4 step 3).
    Schema { schema: u64, fix_id: FixId },
    /// Schema 1, parsed whole, of class `code` or `kb`, or with an attachment.
    Body(FixBody),
}

impl FixBody {
    /// Parse a body strictly (module doc): the size first, then UTF-8, the duplicate-key pass,
    /// `schema`, and for schema 1 every field.
    pub fn parse(bytes: &[u8]) -> Result<Parsed, FixError> {
        if bytes.is_empty() {
            return Err(FixError::Empty);
        }
        if bytes.len() > MAX_BODY {
            return Err(FixError::TooLarge(bytes.len()));
        }
        std::str::from_utf8(bytes).map_err(|_| FixError::NotUtf8)?;
        no_duplicates(bytes)?;
        let Obj(head) = serde_json::from_slice::<Obj<Head>>(bytes).map_err(|e| classify(&e))?;
        match head.schema {
            0 => return Err(FixError::Schema(0)),
            SCHEMA => {}
            schema => {
                return Ok(Parsed::NeedsLaterRelease(Later::Schema {
                    schema,
                    fix_id: FixId::of(bytes),
                }))
            }
        }
        let Obj(wire) = serde_json::from_slice::<Obj<Wire>>(bytes).map_err(|e| classify(&e))?;
        let fields = Fields::check(wire)?;
        let typed = fields.class == Class::Typed && fields.attachment.is_none();
        let body = FixBody {
            bytes: bytes.into(),
            id: FixId::of(bytes),
            fields: Box::new(fields),
        };
        Ok(if typed {
            Parsed::Typed(body)
        } else {
            Parsed::NeedsLaterRelease(Later::Body(body))
        })
    }

    /// The exact bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// `fix_id`: BLAKE3-256 of [`FixBody::bytes`].
    pub fn fix_id(&self) -> FixId {
        self.id
    }

    /// The author the body names: the key its signature is verified under.
    pub fn author(&self) -> NodeId {
        self.fields.author
    }

    /// `author_seq`, from the author's announce counter (§11.1; the replay check is the
    /// consumer's).
    pub fn author_seq(&self) -> u64 {
        self.fields.author_seq
    }

    /// `epoch`, `None` for `null`.
    pub fn epoch(&self) -> Option<u64> {
        self.fields.epoch
    }

    /// `class`.
    pub fn class(&self) -> Class {
        self.fields.class
    }

    /// `applies_to`.
    pub fn applies_to(&self) -> &AppliesTo {
        &self.fields.applies_to
    }

    /// `incident`.
    pub fn incident(&self) -> &IncidentRef {
        &self.fields.incident
    }

    /// `actions`, each row D4's type.
    pub fn actions(&self) -> &[Action] {
        &self.fields.actions
    }

    /// `evidence`.
    pub fn evidence(&self) -> &Evidence {
        &self.fields.evidence
    }

    /// `not_verified`.
    pub fn not_verified(&self) -> &[String] {
        &self.fields.not_verified
    }

    /// `attachment`, `None` for `null` (always, on a [`Parsed::Typed`] body).
    pub fn attachment(&self) -> Option<&Attachment> {
        self.fields.attachment.as_ref()
    }

    /// Verify `sig` over this body and `attachment_hash` under the author it names (§10.2).
    pub fn verify(&self, attachment_hash: &[u8; 32], sig: &[u8; 64]) -> Result<(), FixError> {
        verify_fix(&self.fields.author, &self.bytes, attachment_hash, sig)
    }
}

/// The fix's signed bytes after its tag (§10.2): `body_len` (u32 LE) ‖ body ‖ `attachment_hash`.
fn fix_message(body: &[u8], attachment_hash: &[u8; 32]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(4 + body.len() + 32);
    msg.extend_from_slice(&le32(body.len()));
    msg.extend_from_slice(body);
    msg.extend_from_slice(attachment_hash);
    msg
}

/// Verify a fix signature (§10.2): `sig` over `111/fix/v1` ‖ `body_len` ‖ `body` ‖
/// `attachment_hash` under `author`, with id111's `verify_strict_tagged`. A body over
/// [`MAX_BODY`] is refused before anything is hashed.
pub fn verify_fix(
    author: &NodeId,
    body: &[u8],
    attachment_hash: &[u8; 32],
    sig: &[u8; 64],
) -> Result<(), FixError> {
    if body.len() > MAX_BODY {
        return Err(FixError::TooLarge(body.len()));
    }
    verify_strict_tagged(author, FIX_TAG, &fix_message(body, attachment_hash), sig)
        .map_err(|_| FixError::BadSignature)
}

// ---------------------------------------------------------------- building and signing (§10.1)

/// The typed fields a fix is built from (§11.3: the sender fills them from the incident, the
/// attempt and the verify log it holds). [`NewFix::build`] writes `schema: 1`, `class: "typed"`,
/// `evidence.reverted: false` and `attachment: null` itself, in §11.1's order, and parses its own
/// output with [`FixBody::parse`], so a field outside its bound is refused by the same rules a
/// receiver applies.
#[derive(Debug, Clone, PartialEq)]
pub struct NewFix {
    /// This node: the signer must hold its key.
    pub author: NodeId,
    /// From the identity handle's `next_announce_counter()` (§11.1).
    pub author_seq: u64,
    /// `null` until Layer 7's epoch has a consumer (§3.5).
    pub epoch: Option<u64>,
    pub applies_to: AppliesTo,
    pub incident: IncidentRef,
    pub actions: Vec<Action>,
    pub evidence: Evidence,
    pub not_verified: Vec<String>,
}

#[derive(Serialize)]
struct Out<'a> {
    schema: u64,
    author: String,
    author_seq: u64,
    epoch: Option<u64>,
    class: &'static str,
    applies_to: OutAppliesTo<'a>,
    incident: OutIncident<'a>,
    actions: &'a [Action],
    evidence: OutEvidence<'a>,
    not_verified: &'a [String],
    attachment: Option<()>,
}

#[derive(Serialize)]
struct OutAppliesTo<'a> {
    category: &'static str,
    layers_run: &'a [u8],
    release: String,
    components: &'a [String],
}

#[derive(Serialize)]
struct OutIncident<'a> {
    fingerprint: &'a Fingerprint,
    cause_id: &'a str,
    diagnosis: &'a str,
}

#[derive(Serialize)]
struct OutEvidence<'a> {
    probe: &'a str,
    result: &'a str,
    before_hash: String,
    after_hash: String,
    reverted: bool,
}

/// A body this module built from typed fields (§10.1, §19 hard rule 6): the only body a signer is
/// handed. A body parsed from bytes is never one.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnBody(FixBody);

impl NewFix {
    /// The body: compact JSON in §11.1's order, `class: "typed"`, `attachment: null`, at most
    /// [`MAX_BODY`] bytes, checked by the strict parse.
    pub fn build(&self) -> Result<OwnBody, FixError> {
        let out = Out {
            schema: SCHEMA,
            author: node_hex(&self.author),
            author_seq: self.author_seq,
            epoch: self.epoch,
            class: Class::Typed.as_str(),
            applies_to: OutAppliesTo {
                category: category_name(self.applies_to.category),
                layers_run: &self.applies_to.layers_run,
                release: self.applies_to.release.canonical(),
                components: &self.applies_to.components,
            },
            incident: OutIncident {
                fingerprint: &self.incident.fingerprint,
                cause_id: &self.incident.cause_id,
                diagnosis: &self.incident.diagnosis,
            },
            actions: &self.actions,
            evidence: OutEvidence {
                probe: &self.evidence.probe,
                result: &self.evidence.result,
                before_hash: hex(&self.evidence.before_hash),
                after_hash: hex(&self.evidence.after_hash),
                reverted: false,
            },
            not_verified: &self.not_verified,
            attachment: None,
        };
        let bytes = serde_json::to_vec(&out).map_err(|_| FixError::Invalid("body"))?;
        match FixBody::parse(&bytes)? {
            Parsed::Typed(body) => Ok(OwnBody(body)),
            Parsed::NeedsLaterRelease(_) => Err(FixError::Invalid("class")),
        }
    }
}

impl OwnBody {
    /// The body.
    pub fn body(&self) -> &FixBody {
        &self.0
    }

    /// Sign through the caller's signer, `sign(tag, msg)` (node111's `Sealer::sign`, i.e.
    /// `Keyset::sign_with_tag`): `tag` is `111/fix/v1` and `msg` is `body_len` ‖ body ‖ 32 zero
    /// bytes, both built here. The signature is verified under the body's author before it is
    /// returned ([`FixError::NotTheSigner`] when the signer holds another key).
    pub fn sign<F>(self, sign: F) -> Result<SignedFix, FixError>
    where
        F: FnOnce(&[u8], &[u8]) -> [u8; 64],
    {
        let sig = sign(FIX_TAG, &fix_message(self.0.bytes(), &NO_ATTACHMENT));
        self.0
            .verify(&NO_ATTACHMENT, &sig)
            .map_err(|_| FixError::NotTheSigner)?;
        Ok(SignedFix { body: self.0, sig })
    }
}

/// A fix this node built and signed, ready for one sealed `PATCH` (§11.2, §11.3).
#[derive(Debug, Clone, PartialEq)]
pub struct SignedFix {
    body: FixBody,
    sig: [u8; 64],
}

impl SignedFix {
    /// The body.
    pub fn body(&self) -> &FixBody {
        &self.body
    }

    /// `fix_id`.
    pub fn fix_id(&self) -> FixId {
        self.body.fix_id()
    }

    /// The author's signature.
    pub fn sig(&self) -> &[u8; 64] {
        &self.sig
    }

    /// The `PATCH` payload (§11.2): `0x01` ‖ `body_len` (u32 LE) ‖ body ‖ `att_len` = 0 (u32 LE) ‖
    /// `sig`: 73 B plus the body.
    pub fn payload(&self) -> Vec<u8> {
        let body = self.body.bytes();
        let mut out = Vec::with_capacity(1 + 4 + body.len() + 4 + 64);
        out.push(PAYLOAD_FIX);
        out.extend_from_slice(&le32(body.len()));
        out.extend_from_slice(body);
        out.extend_from_slice(&le32(0));
        out.extend_from_slice(&self.sig);
        out
    }
}

// ---------------------------------------------------------------- vouches (§10.2, §11.4 step 8)

/// A vouch's kind (§10.2): v1 builds and takes 3 `accepted` and 4 `reverted`; 1 `vouched` and 2
/// `reproduced` are reserved for a later release and refused, with every other byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VouchKind {
    /// 3: the voucher's human accepted the fix.
    Accepted,
    /// 4: the fix's own loop reverted it on the voucher.
    Reverted,
}

impl VouchKind {
    /// The kind byte.
    pub const fn byte(self) -> u8 {
        match self {
            VouchKind::Accepted => 3,
            VouchKind::Reverted => 4,
        }
    }

    /// The kind of a byte: 3 and 4 only.
    pub fn from_byte(b: u8) -> Result<VouchKind, FixError> {
        match b {
            3 => Ok(VouchKind::Accepted),
            4 => Ok(VouchKind::Reverted),
            other => Err(FixError::VouchKind(other)),
        }
    }
}

/// A vouch (§10.2): the voucher (the frame's authenticated sender on receipt), the fix it vouches
/// for, its kind and `voucher_seq` (from the voucher's announce counter; the highest per voucher
/// and fix wins, the receiver's rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vouch {
    pub voucher: NodeId,
    pub fix_id: FixId,
    pub kind: VouchKind,
    pub voucher_seq: u64,
}

impl Vouch {
    /// The signed bytes after the tag: voucher ‖ `fix_id` ‖ kind ‖ `voucher_seq` (u64 LE).
    pub fn signed_input(&self) -> [u8; VOUCH_INPUT_LEN] {
        let mut out = [0u8; VOUCH_INPUT_LEN];
        out[..32].copy_from_slice(self.voucher.as_bytes());
        out[32..64].copy_from_slice(self.fix_id.as_bytes());
        out[64] = self.kind.byte();
        out[65..].copy_from_slice(&self.voucher_seq.to_le_bytes());
        out
    }

    /// Sign through the caller's signer (`tag` `111/fix-vouch/v1`, `msg` [`Vouch::signed_input`],
    /// both built here); verified under `voucher` before it is returned.
    pub fn sign<F>(&self, sign: F) -> Result<SignedVouch, FixError>
    where
        F: FnOnce(&[u8], &[u8]) -> [u8; 64],
    {
        let sig = sign(VOUCH_TAG, &self.signed_input());
        self.verify(&sig).map_err(|_| FixError::NotTheSigner)?;
        Ok(SignedVouch { vouch: *self, sig })
    }

    /// Verify `sig` under `voucher` (§10.2).
    pub fn verify(&self, sig: &[u8; 64]) -> Result<(), FixError> {
        verify_strict_tagged(&self.voucher, VOUCH_TAG, &self.signed_input(), sig)
            .map_err(|_| FixError::BadSignature)
    }
}

/// A vouch this node built and signed (§11.4 step 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedVouch {
    vouch: Vouch,
    sig: [u8; 64],
}

impl SignedVouch {
    /// The vouch.
    pub fn vouch(&self) -> &Vouch {
        &self.vouch
    }

    /// The voucher's signature.
    pub fn sig(&self) -> &[u8; 64] {
        &self.sig
    }

    /// The `PATCH` payload (§11.2): `0x02` ‖ `fix_id` ‖ `kind` ‖ `voucher_seq` (u64 LE) ‖ `sig`,
    /// 106 B (the voucher is the frame's sender, not a payload field).
    pub fn payload(&self) -> [u8; 1 + VOUCH_LEN] {
        let mut out = [0u8; 1 + VOUCH_LEN];
        out[0] = PAYLOAD_VOUCH;
        out[1..33].copy_from_slice(self.vouch.fix_id.as_bytes());
        out[33] = self.vouch.kind.byte();
        out[34..42].copy_from_slice(&self.vouch.voucher_seq.to_le_bytes());
        out[42..].copy_from_slice(&self.sig);
        out
    }
}

// ---------------------------------------------------------------- the PATCH payload (§11.2)

/// A `PATCH` (0x13) payload, its lengths checked (§11.2); nothing in it is trusted until
/// [`FixPayload::open`] or [`VouchPayload::open`] says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Fix(FixPayload),
    Vouch(VouchPayload),
}

/// A fix payload: the body, the attachment (empty in v1) and the signature, as received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixPayload {
    body: Vec<u8>,
    attachment: Vec<u8>,
    sig: [u8; 64],
}

/// A vouch payload: `fix_id`, the kind byte, `voucher_seq` and the signature, as received.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VouchPayload {
    fix_id: FixId,
    kind: u8,
    voucher_seq: u64,
    sig: [u8; 64],
}

/// `n` bytes of `bytes` from `at`, or the length refusal.
fn take(bytes: &[u8], at: usize, n: usize) -> Result<&[u8], FixError> {
    let end = at.checked_add(n).ok_or(FixError::PayloadLength)?;
    bytes.get(at..end).ok_or(FixError::PayloadLength)
}

fn u32_at(bytes: &[u8], at: usize) -> Result<usize, FixError> {
    let b = take(bytes, at, 4)?;
    let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    usize::try_from(n).map_err(|_| FixError::PayloadLength)
}

fn array_at<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], FixError> {
    let mut out = [0u8; N];
    out.copy_from_slice(take(bytes, at, N)?);
    Ok(out)
}

impl Payload {
    /// Split a payload by its type byte and lengths (§11.2): at most one frame; a body length over
    /// [`MAX_BODY`] refused before the body is read; every length equal to the bytes there are.
    pub fn parse(bytes: &[u8]) -> Result<Payload, FixError> {
        if bytes.len() > MAX_PACKET_LEN {
            return Err(FixError::PayloadTooLarge(bytes.len()));
        }
        let (&kind, rest) = bytes.split_first().ok_or(FixError::PayloadLength)?;
        match kind {
            PAYLOAD_FIX => {
                let body_len = u32_at(rest, 0)?;
                if body_len > MAX_BODY {
                    return Err(FixError::TooLarge(body_len));
                }
                let body = take(rest, 4, body_len)?.to_vec();
                let att_at = 4 + body_len;
                let att_len = u32_at(rest, att_at)?;
                let attachment = take(rest, att_at + 4, att_len)?.to_vec();
                let sig_at = att_at + 4 + att_len;
                let sig = array_at::<64>(rest, sig_at)?;
                if rest.len() != sig_at + 64 {
                    return Err(FixError::PayloadLength);
                }
                Ok(Payload::Fix(FixPayload {
                    body,
                    attachment,
                    sig,
                }))
            }
            PAYLOAD_VOUCH => {
                if rest.len() != VOUCH_LEN {
                    return Err(FixError::PayloadLength);
                }
                let voucher_seq = u64::from_le_bytes(array_at::<8>(rest, 33)?);
                Ok(Payload::Vouch(VouchPayload {
                    fix_id: FixId(array_at::<32>(rest, 0)?),
                    kind: rest[32],
                    voucher_seq,
                    sig: array_at::<64>(rest, 41)?,
                }))
            }
            other => Err(FixError::PayloadType(other)),
        }
    }
}

impl FixPayload {
    /// The body bytes, as received.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The attachment bytes, as received (empty in v1).
    pub fn attachment(&self) -> &[u8] {
        &self.attachment
    }

    /// The signature, as received.
    pub fn sig(&self) -> &[u8; 64] {
        &self.sig
    }

    /// The `attachment_hash` the receiver puts into the signed input (§10.2): BLAKE3-256 of the
    /// attachment, or 32 zero bytes when there is none.
    pub fn attachment_hash(&self) -> [u8; 32] {
        if self.attachment.is_empty() {
            NO_ATTACHMENT
        } else {
            *blake3::hash(&self.attachment).as_bytes()
        }
    }

    /// Parse the body strictly and verify the signature (§11.4 step 2), so every `Ok` is signed:
    /// - schema 1: the two-hash rule (the attachment's BLAKE3 equal to the body's
    ///   `attachment.blake3`, its length to `attachment.bytes`, and no attachment without the other),
    ///   then the signature under the author the body names over the attachment's own hash (so an
    ///   attachment whose hash differs from the signed one fails); [`Parsed::Typed`] or, for
    ///   another class or an attachment, [`Later::Body`];
    /// - a later schema, whose author is unread: the signature as `sender`'s, the frame's
    ///   authenticated sender, the only author §11.4 step 3 lets it have; [`Later::Schema`].
    ///
    /// Step 3 itself (the sender equal to a schema-1 body's author) and every later step are the
    /// consumer's.
    pub fn open(&self, sender: &NodeId) -> Result<Parsed, FixError> {
        let hash = self.attachment_hash();
        let parsed = FixBody::parse(&self.body)?;
        match &parsed {
            Parsed::Typed(body) | Parsed::NeedsLaterRelease(Later::Body(body)) => {
                let matches = match body.attachment() {
                    None => self.attachment.is_empty(),
                    Some(att) => {
                        !self.attachment.is_empty()
                            && att.blake3 == hash
                            && u64::try_from(self.attachment.len()).ok() == Some(att.bytes)
                    }
                };
                if !matches {
                    return Err(FixError::AttachmentHash);
                }
                body.verify(&hash, &self.sig)?;
            }
            Parsed::NeedsLaterRelease(Later::Schema { .. }) => {
                verify_fix(sender, &self.body, &hash, &self.sig)?;
            }
        }
        Ok(parsed)
    }
}

impl VouchPayload {
    /// `fix_id`, as received.
    pub fn fix_id(&self) -> FixId {
        self.fix_id
    }

    /// The kind byte, as received.
    pub fn kind_byte(&self) -> u8 {
        self.kind
    }

    /// `voucher_seq`, as received.
    pub fn voucher_seq(&self) -> u64 {
        self.voucher_seq
    }

    /// The vouch as `voucher`'s, the frame's authenticated sender (§11.2): kinds 3 and 4 only
    /// (§10.2), then the signature under `voucher`. Whether `voucher` was sent this fix is the
    /// consumer's (§11.4 step 8).
    pub fn open(&self, voucher: &NodeId) -> Result<Vouch, FixError> {
        let vouch = Vouch {
            voucher: *voucher,
            fix_id: self.fix_id,
            kind: VouchKind::from_byte(self.kind)?,
            voucher_seq: self.voucher_seq,
        };
        vouch.verify(&self.sig)?;
        Ok(vouch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::heal::action::{Ref, Supervised};
    use crate::daemon::services::ServiceId;
    use id111::keyset::Keyset;

    fn keyset(label: u8) -> Keyset {
        let mut b = [0u8; 64];
        b[..32].copy_from_slice(blake3::hash(&[b'a', label]).as_bytes());
        b[32..].copy_from_slice(blake3::hash(&[b'e', label]).as_bytes());
        Keyset::from_bytes(&b).unwrap()
    }

    fn new_fix(author: NodeId) -> NewFix {
        NewFix {
            author,
            author_seq: 9,
            epoch: None,
            applies_to: AppliesTo {
                category: Category::Node2B,
                layers_run: vec![0, 1, 2, 3, 5],
                release: "2026.11.16".parse().unwrap(),
                components: vec![],
            },
            incident: IncidentRef {
                fingerprint: Fingerprint::of("model", "child_exit").unwrap(),
                cause_id: "held_degraded".into(),
                diagnosis: "The model stays degraded until a restart is asked.".into(),
            },
            actions: vec![Action::ServiceRestart {
                service_id: Ref::<Supervised>::Subject,
            }],
            evidence: Evidence {
                probe: "row_live".into(),
                result: "passed".into(),
                before_hash: [1; 32],
                after_hash: [2; 32],
            },
            not_verified: vec![],
        }
    }

    #[test]
    fn a_built_body_parses_back_typed_and_keeps_its_bytes() {
        let k = keyset(1);
        let own = new_fix(k.node_id()).build().unwrap();
        let bytes = own.body().bytes().to_vec();
        assert!(bytes.starts_with(b"{\"schema\":1,\"author\":\""));
        match FixBody::parse(&bytes).unwrap() {
            Parsed::Typed(b) => {
                assert_eq!(b.bytes(), &bytes[..]);
                assert_eq!(b.fix_id(), FixId::of(&bytes));
                assert_eq!(b.class(), Class::Typed);
                assert_eq!(b.incident().cause_id, "held_degraded");
                assert_eq!(b.actions().len(), 1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn sign_hands_the_signer_the_tag_and_the_bytes_built_here() {
        let k = keyset(1);
        let own = new_fix(k.node_id()).build().unwrap();
        let body = own.body().bytes().to_vec();
        let mut seen = None;
        let signed = own
            .sign(|tag, msg| {
                seen = Some((tag.to_vec(), msg.to_vec()));
                k.sign_with_tag(tag, msg)
            })
            .unwrap();
        let (tag, msg) = seen.unwrap();
        assert_eq!(tag, FIX_TAG);
        let mut want = (body.len() as u32).to_le_bytes().to_vec();
        want.extend_from_slice(&body);
        want.extend_from_slice(&[0u8; 32]);
        assert_eq!(msg, want);
        assert_eq!(signed.payload().len(), 1 + 4 + body.len() + 4 + 64);
    }

    #[test]
    fn a_signer_with_another_key_signs_nothing() {
        let (author, other) = (keyset(1), keyset(2));
        let own = new_fix(author.node_id()).build().unwrap();
        assert_eq!(
            own.sign(|t, m| other.sign_with_tag(t, m)),
            Err(FixError::NotTheSigner)
        );
        let v = Vouch {
            voucher: author.node_id(),
            fix_id: FixId([7; 32]),
            kind: VouchKind::Accepted,
            voucher_seq: 1,
        };
        assert_eq!(
            v.sign(|t, m| other.sign_with_tag(t, m)),
            Err(FixError::NotTheSigner)
        );
    }

    #[test]
    fn the_builder_refuses_a_field_out_of_bounds() {
        let k = keyset(1);
        let mut f = new_fix(k.node_id());
        f.incident.cause_id = "x".repeat(MAX_CAUSE_ID + 1);
        assert_eq!(f.build(), Err(FixError::Invalid("incident.cause_id")));
        let mut f = new_fix(k.node_id());
        f.incident.diagnosis = "d".repeat(MAX_DIAGNOSIS + 1);
        assert_eq!(f.build(), Err(FixError::Invalid("incident.diagnosis")));
        let mut f = new_fix(k.node_id());
        f.applies_to.layers_run = vec![3, 1];
        assert_eq!(f.build(), Err(FixError::Invalid("applies_to.layers_run")));
        let mut f = new_fix(k.node_id());
        f.actions.clear();
        assert_eq!(f.build(), Err(FixError::Invalid("actions")));
        let mut f = new_fix(k.node_id());
        f.not_verified = vec!["n".repeat(MAX_NOTE); MAX_NOT_VERIFIED];
        f.incident.diagnosis = "d".repeat(MAX_DIAGNOSIS);
        f.applies_to.components = (0..MAX_COMPONENTS).map(|i| format!("c{i:039}")).collect();
        f.actions = vec![
            Action::ServiceRestart {
                service_id: Ref::Id(Supervised(ServiceId::Model)),
            };
            MAX_ACTIONS
        ];
        assert!(matches!(f.build(), Err(FixError::TooLarge(_))));
    }

    #[test]
    fn the_kind_bytes() {
        assert_eq!(VouchKind::Accepted.byte(), 3);
        assert_eq!(VouchKind::Reverted.byte(), 4);
        for b in [0u8, 1, 2, 5, 255] {
            assert_eq!(VouchKind::from_byte(b), Err(FixError::VouchKind(b)));
        }
    }

    #[test]
    fn hex_round_trips_and_refuses_upper_case() {
        let id = FixId([0xab; 32]);
        assert_eq!(FixId::from_hex(&id.to_hex()), Some(id));
        assert_eq!(FixId::from_hex(&id.to_hex().to_uppercase()), None);
        assert_eq!(FixId::from_hex("ab"), None);
    }
}
