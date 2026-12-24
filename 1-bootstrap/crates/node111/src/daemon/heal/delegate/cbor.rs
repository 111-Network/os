//! Layer 9 (§12.1 the op set, its map keys and their caps; §12.3 "dropped and counted"; §24 D30
//! "off the node goes only text 111 wrote"; G23 (9)'s codec half): the `AGENT_OP` payload codec,
//! row D8. The member's sender is row D42's (`delegate::member`), the hub's consumer rows D43 and
//! D54's (`delegate::hub`); this file builds and reads the bytes and nothing else.
//!
//! **The payload** (§12.1): `schema (1) = 0x01 ‖ op (1) ‖ a deterministic CBOR map` (RFC 8949
//! §4.2.1) with unsigned integer keys, encoded and decoded with `ciborium` (row L5's direct edge).
//! The op set is closed: [`Op::Diagnose`] `0x01` (member → home hub), [`Op::Diagnosis`] `0x02` and
//! [`Op::Refuse`] `0x03` (hub → member). An unknown schema ([`DecodeError::Schema`]; an old node
//! drops a newer one) or an unknown op ([`DecodeError::Op`]) is refused before the map is read, and
//! a payload over [`MAX_PAYLOAD`] before a byte of it is parsed.
//!
//! **The keys** (§12.1's table; every key of an op present exactly once, no other key, so one
//! request has one encoding and the hub's request hash, §12.4, is a function of the request):
//!
//! - [`Diagnose`]: 0 `req_id` (a byte string of [`REQ_ID_LEN`] bytes from the OS random source,
//!   [`ReqId::mint`]) · 1 the fingerprint `[layer, subject, reason]` (layer 0 to 9; subject at
//!   most [`MAX_SUBJECT`] B; reason at most [`MAX_REASON`] B) · 2 severity (an unsigned integer:
//!   0 `warning`, 1 `error`, 2 `critical`, §3.5's order) · 3 count · 4 release (at most
//!   [`MAX_RELEASE`] B) · 5 target triple (at most [`MAX_TRIPLE`] B) · 6 category (at most
//!   [`MAX_CATEGORY`] B) · 7 checks `[[check_id, bool]]`, at most [`MAX_CHECKS`], an id at most
//!   [`MAX_CHECK_ID`] B and once · 8 ruled-out cause ids, at most [`MAX_RULED_OUT`] of at most
//!   [`MAX_CAUSE_ID`] B, each once · 9 matched literals, at most [`MAX_LITERALS`] of 1 to
//!   [`MAX_LITERAL`] B, each once (the literal a `log_contains` check matched, text 111 wrote;
//!   never a log line, §3.5, §24 D30).
//! - [`Diagnosis`]: 0 `req_id` · 1 hub release · 2 `cause_id` (at most [`MAX_CAUSE_ID`] B, or
//!   [`UNKNOWN_CAUSE`]) · 3 `checks_satisfied` (per-mille, 0 to 1,000) · 4 `agreement` (0 to 3) · 5
//!   actions, at most [`MAX_ACTIONS`], each `{0 action, 1 target, 2 args}` and at most
//!   [`MAX_ACTION`] B encoded (the member reads them only through §11.4 step 6's peer subset;
//!   field 1 is never used there) · 6 narrative, at most [`MAX_NARRATIVE`] B, one line (the hub
//!   playbook's cause text, never model text).
//! - [`Refuse`]: 0 `req_id` · 1 reason, 1 to 6 ([`RefuseReason`]): 15 B on the wire, within
//!   [`MAX_REFUSE`].
//!
//! The words (a subject, a reason, an id, a release, a triple, a category, an action, a target,
//! an argument) are ASCII words with no space; a literal and the narrative are one line held to
//! the layer's one rule for a peer's text ([`misleads`]: no control, line separator, bidi or
//! invisible character; refused, never stripped). The narrative is the one free-text field and
//! key 9 the only text taken from a log check; an action's arguments are words, integers or
//! booleans, never free text (the peer subset shows an `advise` or `human_step` with this node's
//! own text, §11.4 step 6).
//!
//! **Deterministic only** (§12.1). Before `ciborium` reads the map, one walk over its bytes
//! refuses every form RFC 8949 §4.2.1 excludes: keys out of bytewise order of their encodings,
//! a duplicate key, an indefinite length, an argument (an integer, a length) not in its shortest
//! form ([`DecodeError::NotDeterministic`] with its [`Form`]). Such a map is refused, never
//! re-encoded; the consumer drops and counts it and answers nothing (G23 (9)). The walk also
//! refuses what no op holds (a negative integer, a float, `null`, a tag, a nesting deeper than
//! [`MAX_NESTING`]) and trailing bytes; then `ciborium` reads the map into a `Value` and the op's
//! shape and caps are checked whole ([`DecodeError::Field`]). An error names a key and a rule,
//! never a byte of the peer's text.
//!
//! **Encoding** builds the map in key order (an argument map's words in their encodings' order:
//! length first, then bytes) and writes it with `ciborium`, which writes every argument in its
//! shortest form and every length definite; the same walk then reads the result, so a payload
//! this file writes is one this file reads. The caps are checked before a byte is written, by the
//! same rules a decode applies ([`EncodeError::Field`]).
//!
//! **Lock-amendment candidates (§12.1).** Two caps are narrower than a value every node can hold:
//! - the fingerprint's reason, 24 B: the compiled vocabulary holds `release_reverted_at_start`
//!   (25 B), so [`MAX_REASON`] is 32 B (the lead's default);
//! - a release, 10 B: a same-day respin is `YYYY.MM.DD.N` (D12; `crate::calver`), so 10 B would
//!   leave a node on a respin unable to ask or to answer; [`MAX_RELEASE`] is 14 B.
//!
//! **What a record can hold and the wire cannot** (§12.1's caps as locked; the sender's to settle
//! before it encodes, row D42). [`AgentOp::encode`] cuts nothing and refuses:
//! - a component's id is a subject of up to 40 B (`is_component_id`), the wire's 24 B
//!   ([`MAX_SUBJECT`]): an incident of a component with a longer id cannot be asked about;
//! - a record keeps up to 16 ruled-out causes (`incident::MAX_CAUSES`), the wire 8
//!   ([`MAX_RULED_OUT`]): the sender picks which;
//! - grammar v1 refuses only control characters in a `log_contains` literal, the wire every
//!   [`misleads`] character: such a literal cannot be sent.
//!
//! Static data and parsing only: nothing is sent, read, opened or spawned here.

use crate::daemon::heal::fix::body::misleads;
use crate::daemon::heal::incident::{Fingerprint, Severity};
use crate::daemon::heal::playbook::grammar;
use ciborium::value::{Integer, Value};
use std::collections::BTreeMap;
use std::fmt;

/// The payload's first byte: the schema this release writes and reads (§12.1).
pub const SCHEMA: u8 = 0x01;
/// The largest payload read at all, checked before a byte is parsed: above the largest op the
/// caps allow (a `diagnose` at every cap, 860 B).
pub const MAX_PAYLOAD: usize = 1024;
/// `req_id`: 8 bytes from the OS random source (§12.1).
pub const REQ_ID_LEN: usize = 8;
/// The highest layer (§3.4).
pub const MAX_LAYER: u8 = 9;
/// A fingerprint's subject at most (bytes, §12.1).
pub const MAX_SUBJECT: usize = 24;
/// A fingerprint's reason at most (bytes): 32, the lead's default over §12.1's 24, which
/// `release_reverted_at_start` (25 B) exceeds (module doc).
pub const MAX_REASON: usize = 32;
/// A release at most (bytes): 14, a calver with its same-day respin (`YYYY.MM.DD.NNN`), over
/// §12.1's 10, which holds no respin (module doc).
pub const MAX_RELEASE: usize = 14;
/// A target triple at most (bytes, §12.1).
pub const MAX_TRIPLE: usize = 32;
/// A device category at most (bytes, §12.1: `1`, `2A`, `2B`, `3`).
pub const MAX_CATEGORY: usize = 3;
/// The most checks of one request (§12.1).
pub const MAX_CHECKS: usize = 16;
/// A check id at most (bytes, §12.1; grammar v1's own bound, §6.2).
pub const MAX_CHECK_ID: usize = 16;
/// The most ruled-out cause ids of one request (§12.1).
pub const MAX_RULED_OUT: usize = 8;
/// A cause id at most (bytes, §12.1; grammar v1's own bound, §6.2).
pub const MAX_CAUSE_ID: usize = 24;
/// The most matched literals of one request (§12.1, §24 D30).
pub const MAX_LITERALS: usize = 3;
/// A matched literal at most (bytes, §12.1, §24 D30; grammar v1's `log_contains` bound, §6.2).
pub const MAX_LITERAL: usize = 64;
/// The most actions of one reply (§12.1).
pub const MAX_ACTIONS: usize = 3;
/// One action's map at most, encoded (bytes, §12.1).
pub const MAX_ACTION: usize = 80;
/// The narrative at most (bytes, §12.1).
pub const MAX_NARRATIVE: usize = 256;
/// `checks_satisfied` at most (per-mille, §12.1).
pub const MAX_PER_MILLE: u16 = 1000;
/// `agreement` at most (§12.1: 0 to 3).
pub const MAX_AGREEMENT: u8 = 3;
/// A `refuse` payload at most (bytes, §12.1).
pub const MAX_REFUSE: usize = 16;
/// The containers one op nests at most: a reply's map, its actions, an action, its arguments.
pub const MAX_NESTING: usize = 4;
/// The `cause_id` of a reply that names none (§12.1; grammar v1 names no cause `unknown`).
pub const UNKNOWN_CAUSE: &str = "unknown";

// The lengths and the check count grammar v1 admits (§6.2) are within §12.1's caps, and so is
// `unknown`. Not covered, since the wire is narrower: a component's id, the number of ruled-out
// causes and a literal's characters (module doc).
const _: () = assert!(
    grammar::MAX_CHECK_ID <= MAX_CHECK_ID
        && grammar::MAX_CAUSE_ID <= MAX_CAUSE_ID
        && grammar::MAX_LITERAL <= MAX_LITERAL
        && grammar::MAX_LEAVES <= MAX_CHECKS
        && UNKNOWN_CAUSE.len() <= MAX_CAUSE_ID
);

// ---------------------------------------------------------------- the op set (§12.1)

/// The three ops of v1, closed (§12.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    /// `0x01`, member → home hub.
    Diagnose,
    /// `0x02`, hub → member.
    Diagnosis,
    /// `0x03`, hub → member.
    Refuse,
}

impl Op {
    /// The op byte.
    pub fn byte(self) -> u8 {
        match self {
            Op::Diagnose => 0x01,
            Op::Diagnosis => 0x02,
            Op::Refuse => 0x03,
        }
    }

    /// The op of a byte; `None` for a byte v1 does not define.
    pub fn from_byte(b: u8) -> Option<Op> {
        match b {
            0x01 => Some(Op::Diagnose),
            0x02 => Some(Op::Diagnosis),
            0x03 => Some(Op::Refuse),
            _ => None,
        }
    }

    /// The op's name (§12.1).
    pub fn name(self) -> &'static str {
        match self {
            Op::Diagnose => "diagnose",
            Op::Diagnosis => "diagnosis",
            Op::Refuse => "refuse",
        }
    }
}

/// A request's id: 8 bytes from the OS random source (§12.1), the same on every re-send (§12.2).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReqId([u8; REQ_ID_LEN]);

impl ReqId {
    /// A new id from the OS random source (`getrandom`); a failing source mints nothing.
    pub fn mint() -> Result<ReqId, getrandom::Error> {
        let mut raw = [0u8; REQ_ID_LEN];
        getrandom::getrandom(&mut raw)?;
        Ok(ReqId(raw))
    }

    /// The id of these bytes (a stored record's, a test's).
    pub fn from_bytes(raw: [u8; REQ_ID_LEN]) -> ReqId {
        ReqId(raw)
    }

    /// The 8 bytes.
    pub fn as_bytes(&self) -> &[u8; REQ_ID_LEN] {
        &self.0
    }
}

impl fmt::Display for ReqId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for ReqId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReqId({self})")
    }
}

/// The fingerprint as it travels: `[layer, subject, reason]` (§12.1). Checked against the wire's
/// caps only: the hub reads it against its own vocabulary (row D43).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WireFingerprint {
    /// 0 to [`MAX_LAYER`].
    pub layer: u8,
    /// A word of at most [`MAX_SUBJECT`] B.
    pub subject: String,
    /// A word of at most [`MAX_REASON`] B.
    pub reason: String,
}

impl WireFingerprint {
    /// An incident's fingerprint (§3.4). A component id longer than [`MAX_SUBJECT`] is copied
    /// whole and refused by [`AgentOp::encode`].
    pub fn of(fp: &Fingerprint) -> WireFingerprint {
        WireFingerprint {
            layer: fp.layer(),
            subject: fp.subject().to_owned(),
            reason: fp.reason_code().to_owned(),
        }
    }
}

/// One check's result: `[check_id, bool]` (§12.1 key 7).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CheckResult {
    /// The check's id, a word of at most [`MAX_CHECK_ID`] B.
    pub id: String,
    /// Its value.
    pub value: bool,
}

/// `diagnose`, member → home hub (§12.1, §12.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnose {
    /// Key 0.
    pub req_id: ReqId,
    /// Key 1.
    pub fingerprint: WireFingerprint,
    /// Key 2: 0 `warning`, 1 `error`, 2 `critical`.
    pub severity: Severity,
    /// Key 3: the incident's count (§3.4).
    pub count: u64,
    /// Key 4: the member's release.
    pub release: String,
    /// Key 5: the member's target triple.
    pub triple: String,
    /// Key 6: the member's device category.
    pub category: String,
    /// Key 7: the checks T0 ran (§5.1).
    pub checks: Vec<CheckResult>,
    /// Key 8: the cause ids T0 ruled out.
    pub ruled_out: Vec<String>,
    /// Key 9: the literals a `log_contains` check matched (never a log line).
    pub literals: Vec<String>,
}

/// One argument of a reply's action: a word, an unsigned integer or a boolean, never free text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ArgValue {
    /// A word (no space, no control character).
    Word(String),
    /// An unsigned integer.
    Uint(u64),
    /// A boolean.
    Bool(bool),
}

/// One action of a reply: `{0 action, 1 target, 2 args}`, at most [`MAX_ACTION`] B (§12.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireAction {
    /// The action's name (§7.2), a word.
    pub action: String,
    /// The target, a word or empty; never used by the member (§11.4 step 6).
    pub target: String,
    /// The arguments by name, each name a word once.
    pub args: BTreeMap<String, ArgValue>,
}

/// `diagnosis`, hub → member (§12.1, §12.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    /// Key 0: the request's.
    pub req_id: ReqId,
    /// Key 1: the hub's release.
    pub release: String,
    /// Key 2: a cause id of the hub's playbook, or [`UNKNOWN_CAUSE`].
    pub cause_id: String,
    /// Key 3: per-mille, 0 to [`MAX_PER_MILLE`].
    pub checks_satisfied: u16,
    /// Key 4: 0 to [`MAX_AGREEMENT`].
    pub agreement: u8,
    /// Key 5: at most [`MAX_ACTIONS`].
    pub actions: Vec<WireAction>,
    /// Key 6: the hub playbook's one-line cause text.
    pub narrative: String,
}

/// A `refuse` reason (§12.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefuseReason {
    /// 1: `heal.serve_members` is off.
    NotServing,
    /// 2: the sender is not an `enrolled` member.
    NotEnrolled,
    /// 3: busy; retried on the next link-attribution event (§12.2).
    Busy,
    /// 4: nothing to say.
    NothingToSay,
    /// 5: an unsupported schema, or check ids not all in the hub's playbook.
    Unsupported,
    /// 6: `request_changed`; never retried.
    RequestChanged,
}

impl RefuseReason {
    /// The reason's number, 1 to 6.
    pub fn code(self) -> u8 {
        match self {
            RefuseReason::NotServing => 1,
            RefuseReason::NotEnrolled => 2,
            RefuseReason::Busy => 3,
            RefuseReason::NothingToSay => 4,
            RefuseReason::Unsupported => 5,
            RefuseReason::RequestChanged => 6,
        }
    }

    /// The reason of a number; `None` outside 1 to 6.
    pub fn from_code(n: u64) -> Option<RefuseReason> {
        match n {
            1 => Some(RefuseReason::NotServing),
            2 => Some(RefuseReason::NotEnrolled),
            3 => Some(RefuseReason::Busy),
            4 => Some(RefuseReason::NothingToSay),
            5 => Some(RefuseReason::Unsupported),
            6 => Some(RefuseReason::RequestChanged),
            _ => None,
        }
    }
}

/// `refuse`, hub → member (§12.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refuse {
    /// Key 0: the request's.
    pub req_id: ReqId,
    /// Key 1.
    pub reason: RefuseReason,
}

/// One `AGENT_OP` payload (§12.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentOp {
    /// `0x01`.
    Diagnose(Diagnose),
    /// `0x02`.
    Diagnosis(Diagnosis),
    /// `0x03`.
    Refuse(Refuse),
}

// ---------------------------------------------------------------- errors

/// A form RFC 8949 §4.2.1 excludes (§12.1's four).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Form {
    /// A map's keys not in the bytewise order of their encodings.
    KeysOutOfOrder,
    /// A key twice in one map.
    DuplicateKey,
    /// An indefinite-length string, array or map.
    IndefiniteLength,
    /// An argument (an integer, a length) not in its shortest form.
    NonShortestInteger,
}

impl Form {
    /// The form's name, for a counter or a log line.
    pub fn name(self) -> &'static str {
        match self {
            Form::KeysOutOfOrder => "keys_out_of_order",
            Form::DuplicateKey => "duplicate_key",
            Form::IndefiniteLength => "indefinite_length",
            Form::NonShortestInteger => "non_shortest_integer",
        }
    }
}

/// Why a payload was refused. Log-safe: a key and a rule, a byte count or the schema or op byte,
/// never a byte of the peer's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// Over [`MAX_PAYLOAD`] bytes, refused before it is parsed.
    TooLarge(usize),
    /// The payload ends before its schema, its op or its map does.
    Truncated,
    /// A schema this release does not read (an old node drops a newer one, §12.1).
    Schema(u8),
    /// An op byte v1 does not define.
    Op(u8),
    /// A map not in the deterministic encoding (§12.1): refused, never re-encoded.
    NotDeterministic(Form),
    /// Not one CBOR item of the op set's types.
    Malformed(&'static str),
    /// A key missing, extra, of the wrong type or over its cap.
    Field(&'static str),
}

impl DecodeError {
    /// One of §12.1's four non-deterministic forms: dropped, counted and never answered (G23 (9)).
    pub fn is_non_deterministic(&self) -> bool {
        matches!(self, DecodeError::NotDeterministic(_))
    }

    /// A short name for the consumer's counter.
    pub fn code(&self) -> &'static str {
        match self {
            DecodeError::TooLarge(_) => "too_large",
            DecodeError::Truncated => "truncated",
            DecodeError::Schema(_) => "unknown_schema",
            DecodeError::Op(_) => "unknown_op",
            DecodeError::NotDeterministic(form) => form.name(),
            DecodeError::Malformed(_) => "malformed",
            DecodeError::Field(_) => "field",
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::TooLarge(n) => {
                write!(f, "AGENT_OP payload of {n} B, over {MAX_PAYLOAD} B")
            }
            DecodeError::Truncated => f.write_str("AGENT_OP payload truncated"),
            DecodeError::Schema(s) => write!(f, "AGENT_OP schema {s:#04x} is not read here"),
            DecodeError::Op(o) => write!(f, "AGENT_OP op {o:#04x} is not in the op set"),
            DecodeError::NotDeterministic(form) => write!(
                f,
                "AGENT_OP map not in the deterministic encoding: {}",
                form.name()
            ),
            DecodeError::Malformed(what) => write!(f, "AGENT_OP map: {what}"),
            DecodeError::Field(what) => write!(f, "AGENT_OP {what}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Why a payload was not built. Log-safe as [`DecodeError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    /// A field over its cap or outside its set (the rule a decode applies).
    Field(&'static str),
    /// `ciborium` failed to write, or wrote what the walk refuses (never expected).
    Cbor,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::Field(what) => write!(f, "cannot build the AGENT_OP payload: {what}"),
            EncodeError::Cbor => f.write_str("cannot build the AGENT_OP payload: CBOR"),
        }
    }
}

impl std::error::Error for EncodeError {}

// ---------------------------------------------------------------- the payload

impl AgentOp {
    /// The op.
    pub fn op(&self) -> Op {
        match self {
            AgentOp::Diagnose(_) => Op::Diagnose,
            AgentOp::Diagnosis(_) => Op::Diagnosis,
            AgentOp::Refuse(_) => Op::Refuse,
        }
    }

    /// The request's id.
    pub fn req_id(&self) -> &ReqId {
        match self {
            AgentOp::Diagnose(d) => &d.req_id,
            AgentOp::Diagnosis(d) => &d.req_id,
            AgentOp::Refuse(r) => &r.req_id,
        }
    }

    /// `0x01 ‖ op ‖ the deterministic map` (§12.1), every cap checked first.
    pub fn encode(&self) -> Result<Vec<u8>, EncodeError> {
        self.validate().map_err(EncodeError::Field)?;
        let mut out = Vec::with_capacity(MAX_PAYLOAD);
        out.push(SCHEMA);
        out.push(self.op().byte());
        ciborium::ser::into_writer(&self.to_value(), &mut out).map_err(|_| EncodeError::Cbor)?;
        match out.get(2..) {
            Some(map) if out.len() <= MAX_PAYLOAD => {
                strict::check(map).map_err(|_| EncodeError::Cbor)?;
            }
            _ => return Err(EncodeError::Cbor),
        }
        Ok(out)
    }

    /// Reads a payload (§12.1): its size, schema and op, then the walk (the deterministic
    /// encoding), then `ciborium`, then the op's keys and caps. Never re-encodes.
    pub fn decode(payload: &[u8]) -> Result<AgentOp, DecodeError> {
        if payload.len() > MAX_PAYLOAD {
            return Err(DecodeError::TooLarge(payload.len()));
        }
        let (&schema, rest) = payload.split_first().ok_or(DecodeError::Truncated)?;
        if schema != SCHEMA {
            return Err(DecodeError::Schema(schema));
        }
        let (&op, map) = rest.split_first().ok_or(DecodeError::Truncated)?;
        let op = Op::from_byte(op).ok_or(DecodeError::Op(op))?;
        strict::check(map)?;
        let value: Value = ciborium::de::from_reader(map)
            .map_err(|_| DecodeError::Malformed("not one CBOR item"))?;
        let decoded = match op {
            Op::Diagnose => Diagnose::from_value(value).map(AgentOp::Diagnose),
            Op::Diagnosis => Diagnosis::from_value(value).map(AgentOp::Diagnosis),
            Op::Refuse => Refuse::from_value(value).map(AgentOp::Refuse),
        }
        .map_err(DecodeError::Field)?;
        decoded.validate().map_err(DecodeError::Field)?;
        Ok(decoded)
    }

    fn validate(&self) -> Result<(), &'static str> {
        match self {
            AgentOp::Diagnose(d) => d.validate(),
            AgentOp::Diagnosis(d) => d.validate(),
            AgentOp::Refuse(_) => Ok(()),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            AgentOp::Diagnose(d) => d.to_value(),
            AgentOp::Diagnosis(d) => d.to_value(),
            AgentOp::Refuse(r) => r.to_value(),
        }
    }
}

// ---------------------------------------------------------------- the words and caps

/// 1 to `max` bytes of `[a-z0-9_.-]`: a subject, a reason, a check or cause id, a triple, an
/// action's name, an argument's name.
fn is_word(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

/// 1 to `max` bytes of `[A-Za-z0-9_.:/@+-]`: an argument's word or a target (never a space).
fn is_arg_word(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'/' | b'@' | b'+' | b'-')
        })
}

/// A calver's characters: 1 to [`MAX_RELEASE`] bytes of `[0-9.]`.
fn is_release(s: &str) -> bool {
    (1..=MAX_RELEASE).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

/// One line of at most `max` bytes (`min` 0 or 1), no character [`misleads`] names: a human reads
/// it on the other node (§11.4, §19).
fn is_line(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && !s.chars().any(misleads)
}

/// No item twice.
fn all_once<T: PartialEq>(items: &[T]) -> bool {
    items
        .iter()
        .enumerate()
        .all(|(i, x)| !items[..i].contains(x))
}

fn severity_code(s: Severity) -> u64 {
    match s {
        Severity::Warning => 0,
        Severity::Error => 1,
        Severity::Critical => 2,
    }
}

fn severity_of(n: u64) -> Option<Severity> {
    match n {
        0 => Some(Severity::Warning),
        1 => Some(Severity::Error),
        2 => Some(Severity::Critical),
        _ => None,
    }
}

impl Diagnose {
    fn validate(&self) -> Result<(), &'static str> {
        let fp = &self.fingerprint;
        if fp.layer > MAX_LAYER {
            return Err("diagnose key 1: a layer of 0 to 9");
        }
        if !is_word(&fp.subject, MAX_SUBJECT) {
            return Err("diagnose key 1: a subject of 1 to 24 B of [a-z0-9_.-]");
        }
        if !is_word(&fp.reason, MAX_REASON) {
            return Err("diagnose key 1: a reason of 1 to 32 B of [a-z0-9_.-]");
        }
        if !is_release(&self.release) {
            return Err("diagnose key 4: a release of 1 to 14 B of [0-9.]");
        }
        if !is_word(&self.triple, MAX_TRIPLE) {
            return Err("diagnose key 5: a target triple of 1 to 32 B of [a-z0-9_.-]");
        }
        if !(1..=MAX_CATEGORY).contains(&self.category.len())
            || !self.category.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Err("diagnose key 6: a category of 1 to 3 B of [A-Za-z0-9]");
        }
        if self.checks.len() > MAX_CHECKS {
            return Err("diagnose key 7: at most 16 checks");
        }
        if !self.checks.iter().all(|c| is_word(&c.id, MAX_CHECK_ID)) {
            return Err("diagnose key 7: a check id of 1 to 16 B of [a-z0-9_.-]");
        }
        let ids: Vec<&str> = self.checks.iter().map(|c| c.id.as_str()).collect();
        if !all_once(&ids) {
            return Err("diagnose key 7: a check id twice");
        }
        if self.ruled_out.len() > MAX_RULED_OUT {
            return Err("diagnose key 8: at most 8 ruled-out cause ids");
        }
        if !self.ruled_out.iter().all(|c| is_word(c, MAX_CAUSE_ID)) {
            return Err("diagnose key 8: a cause id of 1 to 24 B of [a-z0-9_.-]");
        }
        if !all_once(&self.ruled_out) {
            return Err("diagnose key 8: a cause id twice");
        }
        if self.literals.len() > MAX_LITERALS {
            return Err("diagnose key 9: at most 3 matched literals");
        }
        if !self.literals.iter().all(|l| is_line(l, 1, MAX_LITERAL)) {
            return Err("diagnose key 9: a literal of 1 to 64 B on one line, no hidden character");
        }
        if !all_once(&self.literals) {
            return Err("diagnose key 9: a literal twice");
        }
        Ok(())
    }

    fn to_value(&self) -> Value {
        let fp = &self.fingerprint;
        int_map(vec![
            Value::Bytes(self.req_id.0.to_vec()),
            Value::Array(vec![
                uint(u64::from(fp.layer)),
                text(&fp.subject),
                text(&fp.reason),
            ]),
            uint(severity_code(self.severity)),
            uint(self.count),
            text(&self.release),
            text(&self.triple),
            text(&self.category),
            Value::Array(
                self.checks
                    .iter()
                    .map(|c| Value::Array(vec![text(&c.id), Value::Bool(c.value)]))
                    .collect(),
            ),
            Value::Array(self.ruled_out.iter().map(|s| text(s)).collect()),
            Value::Array(self.literals.iter().map(|s| text(s)).collect()),
        ])
    }

    fn from_value(v: Value) -> Result<Diagnose, &'static str> {
        let [k0, k1, k2, k3, k4, k5, k6, k7, k8, k9] =
            fields::<10>(v, "diagnose: a map of keys 0 to 9, each once")?;
        let parts: Result<[Value; 3], _> = get_array(k1, "diagnose key 1: an array")?.try_into();
        let Ok([layer, subject, reason]) = parts else {
            return Err("diagnose key 1: [layer, subject, reason]");
        };
        let fingerprint = WireFingerprint {
            layer: get_uint(layer, "diagnose key 1: a layer of 0 to 9")?
                .try_into()
                .map_err(|_| "diagnose key 1: a layer of 0 to 9")?,
            subject: get_text(subject, "diagnose key 1: a subject, text")?,
            reason: get_text(reason, "diagnose key 1: a reason, text")?,
        };
        let checks = get_array(k7, "diagnose key 7: an array")?
            .into_iter()
            .map(check_result)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Diagnose {
            req_id: get_req_id(k0, "diagnose key 0: req_id, 8 bytes")?,
            fingerprint,
            severity: severity_of(get_uint(k2, "diagnose key 2: severity 0 to 2")?)
                .ok_or("diagnose key 2: severity 0 to 2")?,
            count: get_uint(k3, "diagnose key 3: count, an unsigned integer")?,
            release: get_text(k4, "diagnose key 4: release, text")?,
            triple: get_text(k5, "diagnose key 5: target triple, text")?,
            category: get_text(k6, "diagnose key 6: category, text")?,
            checks,
            ruled_out: get_texts(k8, "diagnose key 8: an array of text")?,
            literals: get_texts(k9, "diagnose key 9: an array of text")?,
        })
    }
}

/// `[check_id, bool]` (key 7).
fn check_result(pair: Value) -> Result<CheckResult, &'static str> {
    let parts: Result<[Value; 2], _> =
        get_array(pair, "diagnose key 7: [check_id, bool]")?.try_into();
    let Ok([id, value]) = parts else {
        return Err("diagnose key 7: [check_id, bool]");
    };
    Ok(CheckResult {
        id: get_text(id, "diagnose key 7: a check id, text")?,
        value: get_bool(value, "diagnose key 7: a check's value, a boolean")?,
    })
}

impl WireAction {
    fn validate(&self) -> Result<(), &'static str> {
        if !is_word(&self.action, MAX_ACTION) {
            return Err("diagnosis key 5: an action's name of [a-z0-9_.-]");
        }
        if !self.target.is_empty() && !is_arg_word(&self.target, MAX_ACTION) {
            return Err("diagnosis key 5: a target, a word or empty");
        }
        for (name, value) in &self.args {
            if !is_word(name, MAX_ACTION) {
                return Err("diagnosis key 5: an argument's name of [a-z0-9_.-]");
            }
            if let ArgValue::Word(w) = value {
                if !is_arg_word(w, MAX_ACTION) {
                    return Err("diagnosis key 5: an argument, a word (no free text)");
                }
            }
        }
        if encoded_len(&self.to_value()) > MAX_ACTION {
            return Err("diagnosis key 5: an action of at most 80 B");
        }
        Ok(())
    }

    /// `{0 action, 1 target, 2 args}`; the arguments in their encodings' order (RFC 8949 §4.2.1:
    /// a text key's encoding is its length's head, then its bytes, so length first, then bytes).
    fn to_value(&self) -> Value {
        let mut args: Vec<(&String, &ArgValue)> = self.args.iter().collect();
        args.sort_by(|(a, _), (b, _)| (a.len(), a.as_bytes()).cmp(&(b.len(), b.as_bytes())));
        int_map(vec![
            text(&self.action),
            text(&self.target),
            Value::Map(
                args.into_iter()
                    .map(|(name, value)| {
                        let value = match value {
                            ArgValue::Word(w) => text(w),
                            ArgValue::Uint(n) => uint(*n),
                            ArgValue::Bool(b) => Value::Bool(*b),
                        };
                        (text(name), value)
                    })
                    .collect(),
            ),
        ])
    }

    fn from_value(v: Value) -> Result<WireAction, &'static str> {
        let [action, target, args] = fields::<3>(
            v,
            "diagnosis key 5: an action, a map of keys 0 to 2, each once",
        )?;
        let Value::Map(args) = args else {
            return Err("diagnosis key 5: an action's args, a map");
        };
        let mut out = BTreeMap::new();
        for (name, value) in args {
            let name = get_text(name, "diagnosis key 5: an argument's name, text")?;
            let value = match value {
                Value::Text(w) => ArgValue::Word(w),
                Value::Bool(b) => ArgValue::Bool(b),
                Value::Integer(n) => ArgValue::Uint(
                    u64::try_from(n)
                        .map_err(|_| "diagnosis key 5: an argument, an unsigned integer")?,
                ),
                _ => return Err("diagnosis key 5: an argument, a word, an integer or a boolean"),
            };
            // The walk refused a duplicate key already; this keeps the map's one-name rule here.
            if out.insert(name, value).is_some() {
                return Err("diagnosis key 5: an argument's name twice");
            }
        }
        Ok(WireAction {
            action: get_text(action, "diagnosis key 5: an action's name, text")?,
            target: get_text(target, "diagnosis key 5: a target, text")?,
            args: out,
        })
    }
}

impl Diagnosis {
    fn validate(&self) -> Result<(), &'static str> {
        if !is_release(&self.release) {
            return Err("diagnosis key 1: a release of 1 to 14 B of [0-9.]");
        }
        if !is_word(&self.cause_id, MAX_CAUSE_ID) {
            return Err("diagnosis key 2: a cause id of 1 to 24 B of [a-z0-9_.-]");
        }
        if self.checks_satisfied > MAX_PER_MILLE {
            return Err("diagnosis key 3: per-mille, 0 to 1000");
        }
        if self.agreement > MAX_AGREEMENT {
            return Err("diagnosis key 4: agreement, 0 to 3");
        }
        if self.actions.len() > MAX_ACTIONS {
            return Err("diagnosis key 5: at most 3 actions");
        }
        self.actions.iter().try_for_each(WireAction::validate)?;
        if !is_line(&self.narrative, 0, MAX_NARRATIVE) {
            return Err("diagnosis key 6: at most 256 B on one line, no hidden character");
        }
        Ok(())
    }

    fn to_value(&self) -> Value {
        int_map(vec![
            Value::Bytes(self.req_id.0.to_vec()),
            text(&self.release),
            text(&self.cause_id),
            uint(u64::from(self.checks_satisfied)),
            uint(u64::from(self.agreement)),
            Value::Array(self.actions.iter().map(WireAction::to_value).collect()),
            text(&self.narrative),
        ])
    }

    fn from_value(v: Value) -> Result<Diagnosis, &'static str> {
        let [k0, k1, k2, k3, k4, k5, k6] =
            fields::<7>(v, "diagnosis: a map of keys 0 to 6, each once")?;
        Ok(Diagnosis {
            req_id: get_req_id(k0, "diagnosis key 0: req_id, 8 bytes")?,
            release: get_text(k1, "diagnosis key 1: release, text")?,
            cause_id: get_text(k2, "diagnosis key 2: cause_id, text")?,
            checks_satisfied: get_uint(k3, "diagnosis key 3: per-mille, 0 to 1000")?
                .try_into()
                .map_err(|_| "diagnosis key 3: per-mille, 0 to 1000")?,
            agreement: get_uint(k4, "diagnosis key 4: agreement, 0 to 3")?
                .try_into()
                .map_err(|_| "diagnosis key 4: agreement, 0 to 3")?,
            actions: get_array(k5, "diagnosis key 5: an array")?
                .into_iter()
                .map(WireAction::from_value)
                .collect::<Result<Vec<_>, _>>()?,
            narrative: get_text(k6, "diagnosis key 6: narrative, text")?,
        })
    }
}

impl Refuse {
    fn to_value(self) -> Value {
        int_map(vec![
            Value::Bytes(self.req_id.0.to_vec()),
            uint(u64::from(self.reason.code())),
        ])
    }

    fn from_value(v: Value) -> Result<Refuse, &'static str> {
        let [k0, k1] = fields::<2>(v, "refuse: a map of keys 0 and 1, each once")?;
        Ok(Refuse {
            req_id: get_req_id(k0, "refuse key 0: req_id, 8 bytes")?,
            reason: RefuseReason::from_code(get_uint(k1, "refuse key 1: a reason of 1 to 6")?)
                .ok_or("refuse key 1: a reason of 1 to 6")?,
        })
    }
}

// ---------------------------------------------------------------- the CBOR values

fn uint(n: u64) -> Value {
    Value::Integer(Integer::from(n))
}

fn text(s: &str) -> Value {
    Value::Text(s.to_owned())
}

/// A map with the keys 0, 1, 2… in order (unsigned integer keys below 24 are one byte each, so
/// numeric order is their encodings' order).
fn int_map(values: Vec<Value>) -> Value {
    Value::Map(
        (0u64..)
            .zip(values)
            .map(|(key, value)| (uint(key), value))
            .collect(),
    )
}

/// A map's values when its keys are exactly 0 to `N - 1` in order (the walk has refused the
/// orders and duplicates already).
fn fields<const N: usize>(v: Value, what: &'static str) -> Result<[Value; N], &'static str> {
    let Value::Map(entries) = v else {
        return Err(what);
    };
    if entries.len() != N {
        return Err(what);
    }
    let values = (0u64..)
        .zip(entries)
        .map(|(want, (key, value))| match key {
            Value::Integer(k) if u64::try_from(k).ok() == Some(want) => Ok(value),
            _ => Err(what),
        })
        .collect::<Result<Vec<_>, _>>()?;
    values.try_into().map_err(|_| what)
}

fn get_uint(v: Value, what: &'static str) -> Result<u64, &'static str> {
    match v {
        Value::Integer(n) => u64::try_from(n).map_err(|_| what),
        _ => Err(what),
    }
}

fn get_text(v: Value, what: &'static str) -> Result<String, &'static str> {
    match v {
        Value::Text(s) => Ok(s),
        _ => Err(what),
    }
}

fn get_bool(v: Value, what: &'static str) -> Result<bool, &'static str> {
    match v {
        Value::Bool(b) => Ok(b),
        _ => Err(what),
    }
}

fn get_array(v: Value, what: &'static str) -> Result<Vec<Value>, &'static str> {
    match v {
        Value::Array(items) => Ok(items),
        _ => Err(what),
    }
}

fn get_texts(v: Value, what: &'static str) -> Result<Vec<String>, &'static str> {
    get_array(v, what)?
        .into_iter()
        .map(|item| get_text(item, what))
        .collect()
}

fn get_req_id(v: Value, what: &'static str) -> Result<ReqId, &'static str> {
    match v {
        Value::Bytes(b) => b.try_into().map(ReqId).map_err(|_| what),
        _ => Err(what),
    }
}

/// The bytes of an argument's head in its shortest form (RFC 8949 §3, §4.2.1).
fn head_len(arg: u64) -> usize {
    match arg {
        0..=23 => 1,
        24..=0xff => 2,
        0x100..=0xffff => 3,
        0x1_0000..=0xffff_ffff => 5,
        _ => 9,
    }
}

/// A value's deterministic encoding's length, counted, never written (the action cap, §12.1).
fn encoded_len(v: &Value) -> usize {
    let len = |n: usize| head_len(u64::try_from(n).unwrap_or(u64::MAX));
    match v {
        Value::Integer(n) => u64::try_from(*n).map_or(9, head_len),
        Value::Bytes(b) => len(b.len()) + b.len(),
        Value::Text(t) => len(t.len()) + t.len(),
        Value::Array(items) => len(items.len()) + items.iter().map(encoded_len).sum::<usize>(),
        Value::Map(entries) => {
            len(entries.len())
                + entries
                    .iter()
                    .map(|(k, v)| encoded_len(k) + encoded_len(v))
                    .sum::<usize>()
        }
        Value::Bool(_) | Value::Null => 1,
        // A float or a tag: no op holds one; counted at the widest head.
        _ => 9,
    }
}

// ---------------------------------------------------------------- the walk (RFC 8949 §4.2.1)

/// One pass over the map's bytes, before `ciborium` reads them: well-formed (RFC 8949 §3), of the
/// op set's types, and in the deterministic encoding (§4.2.1). Reads, allocates one key list per
/// map, recurses at most [`MAX_NESTING`] containers deep, and never panics on input.
mod strict {
    use super::{DecodeError, Form, MAX_NESTING};
    use std::cmp::Ordering;

    /// Exactly one item, nothing after it.
    pub(super) fn check(bytes: &[u8]) -> Result<(), DecodeError> {
        let mut at = 0;
        item(bytes, &mut at, 1)?;
        if at != bytes.len() {
            return Err(DecodeError::Malformed("bytes after the map"));
        }
        Ok(())
    }

    fn take<'a>(b: &'a [u8], at: &mut usize, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = at.checked_add(n).ok_or(DecodeError::Truncated)?;
        let out = b.get(*at..end).ok_or(DecodeError::Truncated)?;
        *at = end;
        Ok(out)
    }

    /// The head's argument, refused when it is not in its shortest form or is indefinite.
    fn argument(b: &[u8], at: &mut usize, major: u8, ai: u8) -> Result<u64, DecodeError> {
        let (n, least) = match ai {
            0..=23 => return Ok(u64::from(ai)),
            24 => (1, 24),
            25 => (2, 0x100),
            26 => (4, 0x1_0000),
            27 => (8, 0x1_0000_0000),
            31 if (2..=5).contains(&major) => {
                return Err(DecodeError::NotDeterministic(Form::IndefiniteLength))
            }
            31 => {
                return Err(DecodeError::Malformed(
                    "an indefinite length on a type with none",
                ))
            }
            _ => return Err(DecodeError::Malformed("a reserved head (28 to 30)")),
        };
        let raw = take(b, at, n)?;
        let arg = raw.iter().fold(0u64, |acc, &x| (acc << 8) | u64::from(x));
        if arg < least {
            return Err(DecodeError::NotDeterministic(Form::NonShortestInteger));
        }
        Ok(arg)
    }

    /// `n` items cannot be in fewer than `n * per` bytes: refuse before looping.
    fn fits(b: &[u8], at: usize, n: u64, per: u64) -> Result<usize, DecodeError> {
        let left = u64::try_from(b.len().saturating_sub(at)).unwrap_or(u64::MAX);
        if n.saturating_mul(per) > left {
            return Err(DecodeError::Truncated);
        }
        usize::try_from(n).map_err(|_| DecodeError::Truncated)
    }

    fn item(b: &[u8], at: &mut usize, depth: usize) -> Result<(), DecodeError> {
        let first = take(b, at, 1)?[0];
        let (major, ai) = (first >> 5, first & 0x1f);
        if major == 7 {
            return match ai {
                20 | 21 => Ok(()),
                31 => Err(DecodeError::Malformed(
                    "a break with no indefinite item open",
                )),
                _ => Err(DecodeError::Malformed(
                    "a simple value or a float (the op set holds false and true only)",
                )),
            };
        }
        let arg = argument(b, at, major, ai)?;
        match major {
            0 => Ok(()),
            1 => Err(DecodeError::Malformed("a negative integer")),
            2 => take(b, at, fits(b, *at, arg, 1)?).map(drop),
            3 => {
                let s = take(b, at, fits(b, *at, arg, 1)?)?;
                std::str::from_utf8(s)
                    .map(drop)
                    .map_err(|_| DecodeError::Malformed("text that is not UTF-8"))
            }
            4 | 5 if depth > MAX_NESTING => {
                Err(DecodeError::Malformed("nested deeper than the op set"))
            }
            4 => {
                for _ in 0..fits(b, *at, arg, 1)? {
                    item(b, at, depth + 1)?;
                }
                Ok(())
            }
            5 => {
                let n = fits(b, *at, arg, 2)?;
                let mut keys: Vec<&[u8]> = Vec::with_capacity(n);
                for _ in 0..n {
                    let start = *at;
                    item(b, at, depth + 1)?;
                    let key = b.get(start..*at).ok_or(DecodeError::Truncated)?;
                    if let Some(&last) = keys.last() {
                        match key.cmp(last) {
                            Ordering::Greater => {}
                            Ordering::Equal => {
                                return Err(DecodeError::NotDeterministic(Form::DuplicateKey))
                            }
                            Ordering::Less if keys.contains(&key) => {
                                return Err(DecodeError::NotDeterministic(Form::DuplicateKey))
                            }
                            Ordering::Less => {
                                return Err(DecodeError::NotDeterministic(Form::KeysOutOfOrder))
                            }
                        }
                    }
                    keys.push(key);
                    item(b, at, depth + 1)?;
                }
                Ok(())
            }
            _ => Err(DecodeError::Malformed("a tag")),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn nd(form: Form) -> Result<(), DecodeError> {
            Err(DecodeError::NotDeterministic(form))
        }

        #[test]
        fn shortest_heads_pass_and_longer_ones_are_refused() {
            for ok in [
                &[0x17][..],
                &[0x18, 0x18],
                &[0x18, 0xff],
                &[0x19, 0x01, 0x00],
                &[0x1a, 0x00, 0x01, 0x00, 0x00],
                &[0x1b, 0, 0, 0, 1, 0, 0, 0, 0],
            ] {
                assert_eq!(check(ok), Ok(()), "{ok:02x?}");
            }
            for bad in [
                &[0x18, 0x17][..],
                &[0x19, 0x00, 0xff],
                &[0x1a, 0x00, 0x00, 0xff, 0xff],
                &[0x1b, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff],
                &[0x78, 0x01, b'a'],
                &[0x99, 0x00, 0x01, 0x00],
            ] {
                assert_eq!(check(bad), nd(Form::NonShortestInteger), "{bad:02x?}");
            }
        }

        #[test]
        fn indefinite_lengths_are_refused_for_every_type_that_has_one() {
            for bad in [
                &[0x5f, 0x41, 0x00, 0xff][..],
                &[0x7f, 0x61, b'a', 0xff],
                &[0x9f, 0x00, 0xff],
                &[0xbf, 0x00, 0x00, 0xff],
            ] {
                assert_eq!(check(bad), nd(Form::IndefiniteLength), "{bad:02x?}");
            }
        }

        #[test]
        fn map_keys_ascend_by_their_encodings_and_appear_once() {
            assert_eq!(check(&[0xa2, 0x00, 0xf4, 0x01, 0xf5]), Ok(()));
            assert_eq!(
                check(&[0xa2, 0x01, 0xf4, 0x00, 0xf5]),
                nd(Form::KeysOutOfOrder)
            );
            assert_eq!(
                check(&[0xa2, 0x00, 0xf4, 0x00, 0xf5]),
                nd(Form::DuplicateKey)
            );
            // 0, 1, 0: a key seen before, not only the last one.
            assert_eq!(
                check(&[0xa3, 0x00, 0xf4, 0x01, 0xf4, 0x00, 0xf4]),
                nd(Form::DuplicateKey)
            );
            // Text keys: "b" (0x61 0x62) before "aa" (0x62 0x61 0x61), length first.
            assert_eq!(
                check(&[0xa2, 0x61, b'b', 0x00, 0x62, b'a', b'a', 0x00]),
                Ok(())
            );
            assert_eq!(
                check(&[0xa2, 0x62, b'a', b'a', 0x00, 0x61, b'b', 0x00]),
                nd(Form::KeysOutOfOrder)
            );
        }

        #[test]
        fn what_no_op_holds_is_refused_and_nothing_panics() {
            for bad in [
                &[0x20][..],
                &[0xc0, 0x00],
                &[0xf6],
                &[0xf7],
                &[0xf9, 0x00, 0x00],
                &[0xfb, 0, 0, 0, 0, 0, 0, 0, 0],
                &[0xff],
                &[0x1c],
                &[0x1f],
                &[0x62, 0xff, 0xfe],
                &[0x00, 0x00],
            ] {
                assert!(
                    matches!(check(bad), Err(DecodeError::Malformed(_))),
                    "{bad:02x?}"
                );
            }
            for cut in [
                &[][..],
                &[0x18],
                &[0x62, b'a'],
                &[0x9b, 0x10, 0, 0, 0, 0, 0, 0, 0],
                &[0xbb, 0x10, 0, 0, 0, 0, 0, 0, 0],
                &[0x5b, 0x10, 0, 0, 0, 0, 0, 0, 0],
            ] {
                assert_eq!(check(cut), Err(DecodeError::Truncated), "{cut:02x?}");
            }
            // Five containers deep is one too many.
            assert_eq!(check(&[0x81, 0x81, 0x81, 0x81, 0x00]), Ok(()));
            assert!(matches!(
                check(&[0x81, 0x81, 0x81, 0x81, 0x81, 0x00]),
                Err(DecodeError::Malformed(_))
            ));
            // Every one- and two-byte input, and every three-byte input under a map head: no panic.
            for a in 0..=255u8 {
                let _ = check(&[a]);
                for b in 0..=255u8 {
                    let _ = check(&[a, b]);
                    let _ = check(&[0xa1, a, b]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::heal::vocab;

    #[test]
    fn every_fingerprint_of_the_vocabulary_is_a_wire_fingerprint() {
        // One reason needs more than §12.1's 24 B (the lead's default, MAX_REASON = 32).
        for row in vocab::ROWS {
            assert!(row.layer <= MAX_LAYER, "{row:?}");
            assert!(is_word(row.subject, MAX_SUBJECT), "{row:?}");
            assert!(is_word(row.reason, MAX_REASON), "{row:?}");
        }
        assert!(vocab::ROWS.iter().any(|r| r.reason.len() > 24));
    }

    #[test]
    fn the_counted_length_is_the_written_length() {
        let action = WireAction {
            action: "settings.set".into(),
            target: "fabric".into(),
            args: BTreeMap::from([
                ("key".into(), ArgValue::Word("fabric.listen_lan".into())),
                ("value".into(), ArgValue::Bool(true)),
                ("n".into(), ArgValue::Uint(70_000)),
            ]),
        };
        let value = action.to_value();
        let mut out = Vec::new();
        ciborium::ser::into_writer(&value, &mut out).expect("a Vec takes the bytes");
        assert_eq!(encoded_len(&value), out.len());
        assert_eq!(strict::check(&out), Ok(()));
        for n in [
            0u64,
            23,
            24,
            255,
            256,
            65_535,
            65_536,
            u64::from(u32::MAX),
            u64::MAX,
        ] {
            let mut out = Vec::new();
            ciborium::ser::into_writer(&uint(n), &mut out).expect("a Vec takes the bytes");
            assert_eq!(head_len(n), out.len(), "{n}");
        }
    }

    #[test]
    fn op_bytes_and_refuse_reasons_round_trip() {
        for op in [Op::Diagnose, Op::Diagnosis, Op::Refuse] {
            assert_eq!(Op::from_byte(op.byte()), Some(op));
        }
        assert_eq!(Op::from_byte(0x00), None);
        assert_eq!(Op::from_byte(0x04), None);
        for n in 1..=6u64 {
            let r = RefuseReason::from_code(n).expect("1 to 6");
            assert_eq!(u64::from(r.code()), n);
        }
        assert_eq!(RefuseReason::from_code(0), None);
        assert_eq!(RefuseReason::from_code(7), None);
    }
}
