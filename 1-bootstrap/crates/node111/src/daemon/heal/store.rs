//! Layer 9 (§4, §4.1 rules 2 and 3, §4.2; Layer 8's J1 to J9): the `heal/` records and the
//! `heal/audit` stream (row D15); row D17 adds the reclaimer and the protected states, row D18 the
//! rest of the degraded modes.
//!
//! **One adapter** ([`HealStore`]) over Layer 8's J9 calls: `put`, `get`, `list`, `append`,
//! `read_stream`, `set_state`, `delete`, each write here exactly one of them (§21: one per
//! transition). [`Kind`] is §4.2's table: each kind's namespace, its store states and its ids; a
//! write in another state is refused before any I/O. `heal/fixes` and `heal/delegations` hold two
//! kinds each, told apart by their states. `heal/grants` (none in v1) and the prune marker's
//! `heal/pruned` are no kind: neither read nor written here, but for the marker of the J7 ring's own
//! cuts. §4.2 gives the ledger no state and J9 takes no empty one, so its records stand in the one
//! word [`LEDGER`].
//!
//! **What is read back is foreign**: another release may have written it. Its size is checked before
//! its parse, a record in no state of §4.2, or one that does not hold together, is counted
//! ([`HealPage::unreadable`]) and left as it is, never an error for the page around it; and an
//! incident written again keeps the members this build does not know ([`Write::keeping`]).
//!
//! **An incident's body** is §3.5's record with its [`Basis`] beside it as `basis`. Its marks are
//! written before the store gave the write its `seq`, so one still at 0 reads as the row's own. An
//! audit entry's `seq` is its row's too, and the body leaves it out.
//!
//! **The in-memory incidents** (§4.1 rule 2): [`HealStore::record`] writes what changed since the
//! last call and everything an earlier call owed. While the store is closed or the class `full` they
//! stay in the table (its 64 the bound) and stay owed; the first call that finds the store open
//! writes them. No timer waits for that and no call opens the store for the owed alone: a store
//! whose open failed is tried again by the next real use, Layer 8's own rule. A closed incident may
//! leave the table while it is owed: how it ended stays here, a few hundred bytes for a record the
//! store holds, and is written over that record, which would else read `open` for good. One the
//! store never held is gone with the table's bound, and counted ([`Recorded::lost`]).
//!
//! **J7**, the store not built: [`Ring`] holds `heal/` in `state/heal/journal.jsonl`, whose record
//! lines Layer 8's import takes (§2.5). Its bound takes what §4.2 lets go, in that order
//! ([`Kind::reclaim`]), leaves J3's marker, and refuses a write rather than drop an open incident.
//! The state reads `journal` and no proposal is filed (§4.1 rule 3). Nothing here is signed (J5) or
//! leaves the node (J6), and only `seq` orders (J4).
#![allow(dead_code)]

use super::incident::{
    AttemptId, Basis, DelegationId, DraftId, Fingerprint, Incident, IncidentId, IncidentState,
    Incidents, Mark, TableError,
};
use super::observer::Table;
use super::text;
use crate::daemon::dashboard::api_v1::proposals::valid_id;
use crate::daemon::state::service::{
    Class, Marker, Ops, Page, Record, ServiceError, StateService, MARKER_ID, MARKER_NS,
    MARKER_STATE, MAX_BODY, MAX_LIMIT,
};
use crate::daemon::state::{self, legacy, Reason, StateError};
use crate::util::fs::{atomic_write, fsync_dir, read_regular};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Write as _};
use std::ops::Range;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The audit trail (§4), a stream of its own.
pub const AUDIT: &str = "heal/audit";
/// The store state of a ledger record (module doc).
pub const LEDGER: &str = "ledger";
/// The audit trail's step in §4.2's reclaim order ([`Kind::reclaim`]).
pub const AUDIT_STEP: u8 = 3;
/// The most bytes the J7 ring holds (§4, J7).
pub const RING_MAX: usize = 1 << 20;
/// What a full ring is cut down to, so a cut serves many writes.
const RING_KEEP: usize = RING_MAX / 2;
/// The room a cut keeps for its marker's line (J3).
const RING_MARKER_MAX: usize = 256;
/// The longest line the ring takes: it fits beside a marker.
const RING_LINE_MAX: usize = RING_MAX - RING_MARKER_MAX;
/// The longest file read as a ring: one another release left longer than [`RING_MAX`] is cut by the
/// next write.
const RING_READ_MAX: usize = 4 * RING_MAX;
/// The largest body of a record whose fields are all bounded; an incident's is §3.5's 64 KiB, its
/// basis and what another release added.
const RECORD_BODY_MAX: usize = 128 << 10;
/// The largest audit body read.
const AUDIT_BODY_MAX: usize = 64 << 10;
/// The longest `probe_result` and `revert_result` (the contract's `AuditEntry`).
const RESULT_MAX: usize = 64;

// ---------------------------------------------------------------- the kinds (§4, §4.2)

/// When §4.2 lets a record go ([`Kind::reclaim`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reclaim {
    /// Not in the state it stands in, one this build does not know included.
    Never,
    /// In this step of the reclaim order.
    Step(u8),
    /// In step 1, and only with the incident its `incident_id` names, once that one is closed (J3):
    /// whoever reclaims asks that incident's state. One that names none, or one no longer held,
    /// goes in step 1 by its own `seq`.
    WithIncident,
}

/// A record kind: one row of §4.2's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Incident,
    Attempt,
    /// The proposed actions beside a proposal (§7.3).
    Proposal,
    /// A fix received or sent, by its `fix_id`.
    Fix,
    /// A trusted author's `high_water`, by the author's NodeId (§11.4 step 3).
    Author,
    /// The member's side of a delegation (§12.5).
    Delegation,
    /// The hub's latest reply to a member, by the member's NodeId (§12.4).
    StoredReply,
    Draft,
    /// The loop ledger, by `sha256(action ‖ target)` (§7.7).
    Ledger,
    Snapshot,
}

impl Kind {
    pub const ALL: [Kind; 10] = [
        Kind::Incident,
        Kind::Attempt,
        Kind::Proposal,
        Kind::Fix,
        Kind::Author,
        Kind::Delegation,
        Kind::StoredReply,
        Kind::Draft,
        Kind::Ledger,
        Kind::Snapshot,
    ];

    /// Its namespace (§4).
    pub fn ns(self) -> &'static str {
        match self {
            Kind::Incident => "heal/incidents",
            Kind::Attempt => "heal/attempts",
            Kind::Proposal => "heal/proposals",
            Kind::Fix | Kind::Author => "heal/fixes",
            Kind::Delegation | Kind::StoredReply => "heal/delegations",
            Kind::Draft => "heal/drafts",
            Kind::Ledger => "heal/ledger",
            Kind::Snapshot => "heal/snapshots",
        }
    }

    /// Its store states (§4.2).
    pub fn states(self) -> &'static [&'static str] {
        match self {
            Kind::Incident => &["open", "closed"],
            Kind::Attempt => &[
                "armed",
                "awaiting_confirm",
                "kept",
                "reverted",
                "revert_failed",
                "revert_blocked",
                "interrupted",
                "dismissed",
            ],
            Kind::Proposal => &["undecided", "decided", "withdrawn"],
            Kind::Fix => &["undecided", "parked", "refused", "decided", "sent"],
            Kind::Author => &["high_water"],
            Kind::Delegation => &["open", "answered", "refused", "cancelled"],
            Kind::StoredReply => &["stored"],
            Kind::Draft => &["open", "exported"],
            Kind::Ledger => &[LEDGER],
            Kind::Snapshot => &["kept"],
        }
    }

    /// When §4.2 lets a record in `state` go. The audit trail is step [`AUDIT_STEP`].
    pub fn reclaim(self, state: &str) -> Reclaim {
        if self.state(state).is_none() {
            return Reclaim::Never;
        }
        match (self, state) {
            (Kind::Incident | Kind::Delegation | Kind::Draft, "open")
            | (Kind::Proposal | Kind::Fix, "undecided")
            | (Kind::Attempt, "armed" | "awaiting_confirm" | "revert_failed" | "revert_blocked")
            | (Kind::Author | Kind::Ledger, _) => Reclaim::Never,
            (Kind::Incident, _) => Reclaim::Step(1),
            (Kind::Attempt | Kind::Proposal, _) => Reclaim::WithIncident,
            (Kind::Fix | Kind::Draft | Kind::Delegation | Kind::StoredReply, _) => Reclaim::Step(2),
            (Kind::Snapshot, _) => Reclaim::Step(4),
        }
    }

    fn state(self, word: &str) -> Option<&'static str> {
        self.states().iter().copied().find(|s| *s == word)
    }

    /// `word` is a state of a kind in this one's namespace.
    fn is_known_beside(self, word: &str) -> bool {
        Kind::ALL
            .iter()
            .any(|k| k.ns() == self.ns() && k.state(word).is_some())
    }

    fn takes_id(self, id: &str) -> bool {
        match self {
            Kind::Incident => IncidentId::parse(id).is_some(),
            Kind::Attempt => AttemptId::parse(id).is_some(),
            Kind::Delegation => DelegationId::parse(id).is_some(),
            Kind::Draft => DraftId::parse(id).is_some(),
            Kind::Fix | Kind::Author | Kind::StoredReply | Kind::Ledger => is_hash(id),
            Kind::Proposal | Kind::Snapshot => valid_id(id),
        }
    }

    /// The record itself names its state (§3.5, §18.4): written whole, never by a `set_state`.
    fn names_state(self) -> bool {
        matches!(self, Kind::Incident | Kind::Attempt)
    }

    fn body_max(self) -> usize {
        match self {
            Kind::Fix | Kind::Draft | Kind::Snapshot => MAX_BODY,
            _ => RECORD_BODY_MAX,
        }
    }
}

fn is_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// ---------------------------------------------------------------- errors

/// A failure of a `heal/` call. Log-safe: a kind, a field name or the store's own reason, never a
/// record's content.
#[derive(Debug)]
pub enum HealError {
    /// Layer 8's answer, `Full` and `Unavailable` among them.
    Service(ServiceError),
    /// A store state §4.2 does not give this kind: nothing was written.
    State(Kind),
    /// An id outside this kind's family: nothing was read or written.
    Id(Kind),
    /// A record or a field outside its bound: nothing was written.
    Invalid(&'static str),
    /// The record stands and this build cannot read it; it is left as it is.
    Unreadable(Kind),
    /// No proposal is filed while the store is not built (§4.1 rule 3).
    NotBuilt,
    /// The J7 ring's file.
    Ring(io::Error),
}

impl HealError {
    /// Nothing was written for want of a store or of room: it may be later (§4.1 rules 2 and 4).
    pub fn is_held(&self) -> bool {
        matches!(
            self,
            HealError::Service(
                ServiceError::Full(_) | ServiceError::State(StateError::Unavailable(_))
            )
        )
    }
}

impl From<ServiceError> for HealError {
    fn from(e: ServiceError) -> Self {
        HealError::Service(e)
    }
}

impl From<io::Error> for HealError {
    fn from(e: io::Error) -> Self {
        HealError::Ring(e)
    }
}

impl fmt::Display for HealError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HealError::Service(e) => e.fmt(f),
            HealError::State(k) => write!(f, "not a state of a {} record (§4.2)", k.ns()),
            HealError::Id(k) => write!(f, "not an id of a {} record", k.ns()),
            HealError::Invalid(what) => write!(f, "a heal/ record whose `{what}` is out of bounds"),
            HealError::Unreadable(k) => {
                write!(f, "a {} record this release cannot read", k.ns())
            }
            HealError::NotBuilt => f.write_str("no proposal is filed without the node-state store"),
            HealError::Ring(e) => write!(f, "{}: {e}", legacy::RING),
        }
    }
}

impl std::error::Error for HealError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            HealError::Service(e) => Some(e),
            HealError::Ring(e) => Some(e),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------- one write, one row

/// One record to write, checked against §4.2 before any I/O.
#[derive(Debug, Clone)]
pub struct Write {
    kind: Kind,
    id: String,
    state: &'static str,
    body: Vec<u8>,
}

impl Write {
    /// `record` (a JSON object) as the record `id` of `kind` in `state`.
    pub fn new(
        kind: Kind,
        id: &str,
        state: &str,
        record: &impl Serialize,
    ) -> Result<Write, HealError> {
        #[derive(Deserialize)]
        struct Named {
            state: String,
        }
        let state = kind.state(state).ok_or(HealError::State(kind))?;
        if !kind.takes_id(id) {
            return Err(HealError::Id(kind));
        }
        let body = serde_json::to_vec(record).map_err(|_| HealError::Invalid("body"))?;
        if body.first() != Some(&b'{') || body.len() > kind.body_max() {
            return Err(HealError::Invalid("body"));
        }
        if kind.names_state()
            && !serde_json::from_slice::<Named>(&body).is_ok_and(|n| n.state == state)
        {
            return Err(HealError::Invalid("state"));
        }
        Ok(Write {
            kind,
            id: id.to_string(),
            state,
            body,
        })
    }

    /// The record as it stands is `old`: its members this write does not name, another release's,
    /// stay. With no room for them the write goes without.
    pub fn keeping(mut self, old: &[u8]) -> Write {
        if old.len() > self.kind.body_max() {
            return self;
        }
        let parse = serde_json::from_slice::<Map<String, Value>>;
        let (Ok(mut whole), Ok(old)) = (parse(&self.body), parse(old)) else {
            return self;
        };
        let named = whole.len();
        for (key, value) in old {
            whole.entry(key).or_insert(value);
        }
        if whole.len() > named {
            if let Ok(body) = serde_json::to_vec(&whole) {
                if body.len() <= self.kind.body_max() {
                    self.body = body;
                }
            }
        }
        self
    }

    /// The write inside a transaction Layer 8 opened: the J2 fold's (§3.3 rule 5), or the one that
    /// files the proposal it belongs to (§7.3). [`Ops`] asks no class whether it is `full`: the
    /// caller asks [`HealStore::may_file`] first.
    pub fn over(&self, ops: &Ops<'_>) -> Result<i64, ServiceError> {
        ops.put(self.kind.ns(), &self.id, self.state, &self.body)
    }
}

/// One record read back: its body is JSON another release may have written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    /// The `seq` of its last write.
    pub seq: i64,
    pub state: &'static str,
    pub body: Vec<u8>,
}

/// One page, oldest `seq` first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealPage<T> {
    /// At most the limit asked for; fewer where the namespace holds another kind too.
    pub items: Vec<T>,
    /// Rows of the page this build cannot read (module doc).
    pub unreadable: usize,
    /// The next page's cursor; `None` on the last.
    pub next_after_seq: Option<i64>,
}

/// A record as its backend holds it, before §4.2 is asked.
struct Raw {
    id: String,
    seq: i64,
    state: String,
    body: Vec<u8>,
}

impl From<Record> for Raw {
    fn from(r: Record) -> Raw {
        Raw {
            id: r.id,
            seq: r.seq,
            state: r.state,
            body: r.body,
        }
    }
}

impl Raw {
    /// The row of `kind`; `None` when it is none this build reads.
    fn row(self, kind: Kind) -> Option<Row> {
        let state = kind.state(&self.state)?;
        (kind.takes_id(&self.id) && self.body.len() <= kind.body_max()).then_some(Row {
            id: self.id,
            seq: self.seq,
            state,
            body: self.body,
        })
    }
}

// ---------------------------------------------------------------- the audit trail (§4)

/// What an audit entry records (§4's fourteen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    Proposed,
    Accepted,
    Applied,
    Kept,
    Reverted,
    RevertFailed,
    Dismissed,
    Undo,
    FixSent,
    FixReceived,
    Delegated,
    Refused,
    RevertBlocked,
    VouchSent,
}

/// Who confirmed a keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditConfirmer {
    Probe,
    Human,
}

/// Whose act it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditBy {
    Human,
    Daemon,
}

/// One `heal/audit` entry (§4; the contract's `AuditEntry`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// The store's, 0 until it is written.
    pub seq: i64,
    pub boot_id: String,
    pub mono_ms: u64,
    pub kind: AuditKind,
    pub proposal_id: Option<String>,
    pub action_hash: Option<String>,
    pub probe_result: Option<String>,
    pub revert_result: Option<String>,
    pub confirmer: Option<AuditConfirmer>,
    pub by: AuditBy,
}

impl AuditEntry {
    /// An entry for what just happened; the caller sets what else it knows.
    pub fn now(kind: AuditKind, by: AuditBy) -> AuditEntry {
        let at = Mark::now(0);
        AuditEntry {
            seq: 0,
            boot_id: at.boot_id().map_or("-", |b| b.as_str()).to_string(),
            mono_ms: at.mono_ms(),
            kind,
            proposal_id: None,
            action_hash: None,
            probe_result: None,
            revert_result: None,
            confirmer: None,
            by,
        }
    }

    fn validate(&self) -> Result<(), HealError> {
        let text = |s: &str, max: usize| !s.is_empty() && s.len() <= max && !text::misleads(s);
        let result = |r: &Option<String>| r.as_deref().is_none_or(|r| text(r, RESULT_MAX));
        for (ok, field) in [
            (text(&self.boot_id, 36), "boot_id"),
            (
                self.proposal_id.as_deref().is_none_or(valid_id),
                "proposal_id",
            ),
            (
                self.action_hash.as_deref().is_none_or(is_hash),
                "action_hash",
            ),
            (result(&self.probe_result), "probe_result"),
            (result(&self.revert_result), "revert_result"),
        ] {
            if !ok {
                return Err(HealError::Invalid(field));
            }
        }
        Ok(())
    }

    /// The entry's body: all of it but the `seq` the store is about to give.
    fn body(&self) -> Result<Vec<u8>, HealError> {
        self.validate()?;
        let mut entry = object(self)?;
        entry.remove("seq");
        serde_json::to_vec(&entry).map_err(|_| HealError::Invalid("body"))
    }

    fn read(seq: i64, body: &[u8]) -> Option<AuditEntry> {
        if body.len() > AUDIT_BODY_MAX {
            return None;
        }
        let mut entry: Map<String, Value> = serde_json::from_slice(body).ok()?;
        entry.insert("seq".into(), seq.into());
        let entry: AuditEntry = serde_json::from_value(Value::Object(entry)).ok()?;
        entry.validate().ok()?;
        Some(entry)
    }
}

fn object(record: &impl Serialize) -> Result<Map<String, Value>, HealError> {
    match serde_json::to_value(record) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(HealError::Invalid("body")),
    }
}

// ---------------------------------------------------------------- the incidents (§3.5)

/// An incident read back (module doc).
#[derive(Debug, Clone)]
pub struct StoredIncident {
    /// The `seq` of its last write.
    pub seq: i64,
    pub incident: Incident,
    basis: Option<Basis>,
}

impl StoredIncident {
    fn read(row: &Row) -> Option<StoredIncident> {
        let mut body: Map<String, Value> = serde_json::from_slice(&row.body).ok()?;
        let basis = body.remove("basis");
        for mark in ["opened", "last", "closed"] {
            if let Some(seq) = body.get_mut(mark).and_then(|m| m.get_mut("seq")) {
                if seq.as_u64() == Some(0) {
                    *seq = row.seq.into();
                }
            }
        }
        let incident: Incident = serde_json::from_value(Value::Object(body)).ok()?;
        (incident.id().as_str() == row.id && state_of(&incident) == row.state).then(|| {
            StoredIncident {
                seq: row.seq,
                incident,
                basis: basis.and_then(|b| serde_json::from_value(b).ok()),
            }
        })
    }

    /// Hold it in `table` again (§4.1 rule 1), with its basis; with one out of bounds, on what the
    /// record alone says ([`Incidents::adopt`]).
    pub fn adopt(self, table: &mut Incidents) -> Result<(), TableError> {
        match table.adopt(self.incident.clone(), self.basis) {
            Err(TableError::Invalid(_)) => table.adopt(self.incident, None),
            done => done,
        }
    }
}

fn state_of(incident: &Incident) -> &'static str {
    match incident.state() {
        IncidentState::Open => "open",
        IncidentState::Closed => "closed",
    }
}

fn incident_body(incident: &Incident) -> Result<Map<String, Value>, HealError> {
    let mut body = object(incident)?;
    let basis = serde_json::to_value(incident.basis()).map_err(|_| HealError::Invalid("basis"))?;
    body.insert("basis".into(), basis);
    Ok(body)
}

/// A mark of it still waits for the store's `seq`: it was opened, bumped or closed since the last
/// write.
fn is_unstamped(incident: &Incident) -> bool {
    [
        Some(incident.opened()),
        Some(incident.last()),
        incident.closed(),
    ]
    .into_iter()
    .flatten()
    .any(|m| m.seq() == 0)
}

/// How a closed incident ended: what [`ended`] puts over the record that stands.
fn end_of(incident: &Incident) -> Option<Map<String, Value>> {
    if incident.is_open() {
        return None;
    }
    let basis = serde_json::to_value(incident.basis()).ok()?;
    let end = json!({
        "severity": incident.severity(),
        "count": incident.count(),
        "state": state_of(incident),
        "last": incident.last(),
        "closed": incident.closed(),
        "dismissed": incident.dismissed(),
        "outcome": incident.outcome(),
        "basis": { "episode": basis["episode"], "recheck": basis["recheck"] },
    });
    object(&end).ok()
}

/// The record that stands as `body`, ended as `end` says; `None` when it is none this build reads.
fn ended(body: &[u8], end: &Map<String, Value>) -> Option<Map<String, Value>> {
    if body.len() > Kind::Incident.body_max() {
        return None;
    }
    let mut whole: Map<String, Value> = serde_json::from_slice(body).ok()?;
    let mut end = end.clone();
    let basis = end.remove("basis");
    whole.extend(end);
    if let (Some(Value::Object(held)), Some(Value::Object(of))) = (whole.get_mut("basis"), basis) {
        held.extend(of);
    }
    Some(whole)
}

/// What one [`HealStore::record`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recorded {
    pub written: usize,
    /// Still only in memory.
    pub owed: usize,
    /// Dropped from the table before any write of it, or before this module saw it closed.
    pub lost: usize,
}

/// The incidents not written yet.
#[derive(Default)]
struct Owed {
    list: Vec<OwedOne>,
    /// The last write failed for a reason of its own: tried again with the next change, never at
    /// every wake.
    failed: bool,
    /// The failure, and the loss, are in the log: each once until all that was owed is written.
    said_failed: bool,
    said_lost: bool,
}

struct OwedOne {
    id: IncidentId,
    /// The store holds an earlier write of it.
    stands: bool,
    /// How it ended ([`end_of`]), as last seen in the table: the table may drop it before there is
    /// room for the write.
    end: Option<Map<String, Value>>,
}

impl Owed {
    /// `id` is owed; whether it was not before.
    fn add(&mut self, id: &IncidentId) -> bool {
        let new = self.list.iter().all(|one| one.id != *id);
        if new {
            self.list.push(OwedOne {
                id: id.clone(),
                stands: false,
                end: None,
            });
        }
        new
    }
}

/// What one try to write an owed incident did.
enum Wrote {
    Done,
    /// It changed while it was written: that change is still owed.
    Changed,
    /// It is in the table no more, and the store holds no record to end.
    Lost,
}

/// The fingerprints of the incidents the store holds, read once and then from the cursor on: every
/// write takes a new `seq`. An entry is one fingerprint this node ever raised, out of the closed
/// vocabulary over its own services and components, so they stay few.
#[derive(Default)]
struct Known {
    /// The `seq` read through.
    through: Option<i64>,
    /// The record of each last written.
    of: HashMap<Fingerprint, IncidentId>,
}

// ---------------------------------------------------------------- the store's state (§18.4)

/// `RepairsStatus.store.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StoreState {
    Open,
    Full,
    Unavailable,
    Journal,
}

/// `RepairsStatus.store`: the state and, when it is not `open`, its reason code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StoreStatus {
    pub state: StoreState,
    pub reason: Option<&'static str>,
}

fn reason_code(reason: &Reason) -> &'static str {
    match reason {
        Reason::NoKey(_) => "no_key",
        Reason::NewerSchema { .. } => "newer_schema",
        Reason::Refused(_) => "refused",
        Reason::OpenFailed(_) => "open_failed",
        Reason::NotMigrated(_) => "not_migrated",
    }
}

// ---------------------------------------------------------------- the adapter

/// The `heal/` records and the audit trail (module doc): one per daemon, cloned freely.
#[derive(Clone)]
pub struct HealStore(Arc<Inner>);

struct Inner {
    backend: Backend,
    owed: Mutex<Owed>,
    known: Mutex<Known>,
}

enum Backend {
    Store(StateService),
    Ring(Ring),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl HealStore {
    /// Over Layer 8's service, or over the J7 ring under `root` when this build has none: chosen
    /// once, at start. A store that is there and does not open is not J7 (§4.1 rule 2).
    pub fn of(service: Option<StateService>, root: &Path) -> HealStore {
        let backend = match service {
            Some(s) => Backend::Store(s),
            None => Backend::Ring(Ring::at(root)),
        };
        HealStore(Arc::new(Inner {
            backend,
            owed: Mutex::default(),
            known: Mutex::default(),
        }))
    }

    /// The store as the Repairs page names it, the J7 ring as its last use found it. Opens nothing.
    pub fn status(&self) -> StoreStatus {
        let (state, reason) = match &self.0.backend {
            Backend::Ring(r) if r.unreadable.load(Ordering::Relaxed) => {
                (StoreState::Journal, Some("journal_unreadable"))
            }
            Backend::Ring(_) => (StoreState::Journal, Some("not_built")),
            Backend::Store(s) => match s.store().unavailable() {
                Some(r) => (StoreState::Unavailable, Some(reason_code(&r))),
                None if s.is_full(Class::Heal) => (StoreState::Full, Some("heal_full")),
                None => (StoreState::Open, None),
            },
        };
        StoreStatus { state, reason }
    }

    /// Whether a proposal, a fix, a delegation or a T1 task may be filed, sent or submitted now
    /// (§4.1 rules 2, 3 and 4).
    pub fn may_file(&self) -> bool {
        self.status().state == StoreState::Open
    }

    /// One record written, its new `seq` returned.
    pub fn put(&self, w: &Write) -> Result<i64, HealError> {
        let (ns, id) = (w.kind.ns(), w.id.as_str());
        match &self.0.backend {
            Backend::Store(s) => Ok(s.put(ns, id, w.state, &w.body)?),
            Backend::Ring(_) if w.kind == Kind::Proposal => Err(HealError::NotBuilt),
            Backend::Ring(r) => r.put(ns, id, w.state, &w.body),
        }
    }

    /// The record's state changed, its new `seq` returned; `None` with no such record. Not for an
    /// incident or an attempt, whose record names its state: those are [`put`](HealStore::put).
    pub fn set_state(&self, kind: Kind, id: &str, state: &str) -> Result<Option<i64>, HealError> {
        let state = kind.state(state).ok_or(HealError::State(kind))?;
        if !kind.takes_id(id) {
            return Err(HealError::Id(kind));
        }
        if kind.names_state() {
            return Err(HealError::Invalid("state"));
        }
        match &self.0.backend {
            Backend::Store(s) => Ok(s.set_state(kind.ns(), id, state)?),
            Backend::Ring(r) => r.set_state(kind.ns(), id, state),
        }
    }

    /// The record, or `None`; [`HealError::Unreadable`] when one stands that this build cannot read.
    pub fn get(&self, kind: Kind, id: &str) -> Result<Option<Row>, HealError> {
        if !kind.takes_id(id) {
            return Err(HealError::Id(kind));
        }
        match self.raw(kind, id)? {
            None => Ok(None),
            Some(raw) if kind.state(&raw.state).is_none() && kind.is_known_beside(&raw.state) => {
                Ok(None)
            }
            Some(raw) => raw.row(kind).map(Some).ok_or(HealError::Unreadable(kind)),
        }
    }

    fn raw(&self, kind: Kind, id: &str) -> Result<Option<Raw>, HealError> {
        match &self.0.backend {
            Backend::Store(s) => Ok(s.get(kind.ns(), id)?.map(Raw::from)),
            Backend::Ring(r) => r.get(kind.ns(), id),
        }
    }

    /// The records of `kind` (in `state`, when given) with a `seq` above `after_seq`.
    pub fn list(
        &self,
        kind: Kind,
        state: Option<&str>,
        after_seq: Option<i64>,
        limit: usize,
    ) -> Result<HealPage<Row>, HealError> {
        let state = match state {
            Some(s) => Some(kind.state(s).ok_or(HealError::State(kind))?),
            // one state beside another kind's five or four: the store's index picks them out
            None if matches!(kind, Kind::Author | Kind::StoredReply) => Some(kind.states()[0]),
            None => None,
        };
        let page = self.raws(kind, state, after_seq, limit)?;
        let mut out = HealPage {
            items: Vec::with_capacity(page.items.len()),
            unreadable: 0,
            next_after_seq: page.next_after_seq,
        };
        for raw in page.items {
            // the other kind of a shared namespace
            if kind.state(&raw.state).is_none() && kind.is_known_beside(&raw.state) {
                continue;
            }
            match raw.row(kind) {
                Some(row) => out.items.push(row),
                None => out.unreadable += 1,
            }
        }
        Ok(out)
    }

    fn raws(
        &self,
        kind: Kind,
        state: Option<&str>,
        after_seq: Option<i64>,
        limit: usize,
    ) -> Result<Page<Raw>, HealError> {
        match &self.0.backend {
            Backend::Store(s) => {
                let p = s.list(kind.ns(), state, after_seq, limit)?;
                Ok(Page {
                    items: p.items.into_iter().map(Raw::from).collect(),
                    next_after_seq: p.next_after_seq,
                })
            }
            Backend::Ring(r) => r.list(kind.ns(), state, after_seq, limit),
        }
    }

    /// The record removed; whether it was there.
    pub fn delete(&self, kind: Kind, id: &str) -> Result<bool, HealError> {
        if !kind.takes_id(id) {
            return Err(HealError::Id(kind));
        }
        match &self.0.backend {
            Backend::Store(s) => Ok(s.delete(kind.ns(), id)?),
            Backend::Ring(r) => r.delete(kind.ns(), id),
        }
    }

    /// One entry appended to the audit trail, its `seq` returned.
    pub fn audit(&self, entry: &AuditEntry) -> Result<i64, HealError> {
        let body = entry.body()?;
        match &self.0.backend {
            Backend::Store(s) => Ok(s.append(AUDIT, &body)?),
            Backend::Ring(r) => r.append(AUDIT, &body),
        }
    }

    /// The audit trail after `after_seq`, oldest first.
    pub fn audit_page(
        &self,
        after_seq: Option<i64>,
        limit: usize,
    ) -> Result<HealPage<AuditEntry>, HealError> {
        let page = match &self.0.backend {
            Backend::Store(s) => {
                let p = s.read_stream(AUDIT, after_seq, limit)?;
                Page {
                    items: p.items.into_iter().map(|e| (e.seq, e.body)).collect(),
                    next_after_seq: p.next_after_seq,
                }
            }
            Backend::Ring(r) => r.read_stream(AUDIT, after_seq, limit)?,
        };
        Ok(read_page(page, |(seq, body)| AuditEntry::read(*seq, body)))
    }

    /// The incident `id`, or `None`; one whose end is still owed reads as it ended. Never called
    /// with the table locked.
    pub fn incident(&self, id: &IncidentId) -> Result<Option<StoredIncident>, HealError> {
        let Some(mut row) = self.get(Kind::Incident, id.as_str())? else {
            return Ok(None);
        };
        let whole = {
            let owed = lock(&self.0.owed);
            let one = owed.list.iter().find(|one| one.id == *id);
            one.and_then(|one| ended(&row.body, one.end.as_ref()?))
        };
        if let Some(body) = whole.and_then(|w| serde_json::to_vec(&w).ok()) {
            (row.state, row.body) = ("closed", body);
        }
        StoredIncident::read(&row)
            .map(Some)
            .ok_or(HealError::Unreadable(Kind::Incident))
    }

    /// The incidents as the store holds them, in `state` when given (§4.1 rule 1 lists the open
    /// ones, after a [`record`](HealStore::record) of what is owed).
    pub fn incidents(
        &self,
        state: Option<&str>,
        after_seq: Option<i64>,
        limit: usize,
    ) -> Result<HealPage<StoredIncident>, HealError> {
        let rows = self.list(Kind::Incident, state, after_seq, limit)?;
        let unreadable = rows.unreadable;
        let page = Page {
            items: rows.items,
            next_after_seq: rows.next_after_seq,
        };
        let mut out = read_page(page, StoredIncident::read);
        out.unreadable += unreadable;
        Ok(out)
    }

    /// The record of `fp` last written, or `None`: looked up before a fingerprint the table does
    /// not hold occurs again (§3.4; `incident`'s module doc, "The store holds what the table does
    /// not"). The first call of a run reads every incident once; a later one what was written since
    /// and the one record it finds, whatever the store holds ([`Known`]). Never called with the
    /// table locked.
    pub fn incident_of(&self, fp: &Fingerprint) -> Result<Option<StoredIncident>, HealError> {
        let mut known = lock(&self.0.known);
        loop {
            let page = self.raws(Kind::Incident, None, known.through, MAX_LIMIT)?;
            for raw in page.items {
                known.through = Some(raw.seq);
                let row = raw.row(Kind::Incident);
                if let Some(read) = row.and_then(|row| StoredIncident::read(&row)) {
                    let i = read.incident;
                    known.of.insert(i.fingerprint().clone(), i.id().clone());
                }
            }
            if page.next_after_seq.is_none() {
                break;
            }
        }
        let Some(id) = known.of.get(fp) else {
            return Ok(None);
        };
        match self.incident(id) {
            Ok(Some(i)) if i.incident.fingerprint() == fp => Ok(Some(i)),
            // reclaimed, or written again as one this build cannot read
            Ok(_) | Err(HealError::Unreadable(_)) => {
                known.of.remove(fp);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Write the incidents of `table` named in `changed`, those opened, bumped or closed since they
    /// were last written, and those an earlier call owed: one write each (module doc). Called after
    /// each change of the table, so the end of a closed one is seen before the table drops it;
    /// never with the table locked.
    pub fn record(&self, table: &Table, changed: &[IncidentId]) -> Recorded {
        let mut owed = lock(&self.0.owed);
        let mut done = Recorded::default();
        let mut fresh = !changed.is_empty();
        {
            let table = table.lock();
            for id in changed {
                owed.add(id);
            }
            for incident in table.iter().filter(|i| is_unstamped(i)) {
                fresh |= owed.add(incident.id());
            }
            owed.list.retain_mut(|one| match table.get(&one.id) {
                Some(i) => {
                    one.stands |= i.opened().seq() != 0;
                    one.end = end_of(i);
                    true
                }
                // the table dropped it: only its end can still be written, over what stands
                None => {
                    let ends = one.stands && one.end.is_some();
                    done.lost += usize::from(!ends);
                    ends
                }
            });
        }
        if !owed.list.is_empty() && self.is_worth_trying(fresh, owed.failed) {
            let mut left = Vec::new();
            let mut stopped = false;
            owed.failed = false;
            for mut one in std::mem::take(&mut owed.list) {
                if stopped {
                    left.push(one);
                    continue;
                }
                match self.write_incident(table, &one) {
                    Ok(Wrote::Done) => done.written += 1,
                    Ok(Wrote::Changed) => {
                        done.written += 1;
                        one.stands = true;
                        left.push(one);
                    }
                    Ok(Wrote::Lost) => done.lost += 1,
                    Err(e) => {
                        // the next one meets the same: no room, no store, or the ring's file
                        stopped = e.is_held() || matches!(e, HealError::Ring(_));
                        // a full ring has no flag that would answer before the next try
                        owed.failed |= !e.is_held() || matches!(self.0.backend, Backend::Ring(_));
                        if !e.is_held() && !std::mem::replace(&mut owed.said_failed, true) {
                            eprintln!("111 heal: an incident is not written: {e}");
                        }
                        left.push(one);
                    }
                }
            }
            owed.list = left;
        }
        if done.lost > 0 && !std::mem::replace(&mut owed.said_lost, true) {
            eprintln!(
                "111 heal: closed incidents left memory before they could be written: {}",
                done.lost
            );
        }
        if done.written > 0 && owed.list.is_empty() {
            (owed.said_failed, owed.said_lost) = (false, false);
        }
        done.owed = owed.list.len();
        done
    }

    /// Asked of memory alone: a write now is a use the change makes, or meets a store that is open
    /// to it.
    fn is_worth_trying(&self, fresh: bool, failed: bool) -> bool {
        if let Backend::Store(s) = &self.0.backend {
            if let Some(reason) = s.store().unavailable() {
                return fresh && !reason.is_sticky();
            }
            if s.is_full(Class::Heal) {
                return false;
            }
        }
        fresh || !failed
    }

    /// The incident as the table holds it, one the table dropped by its end alone.
    fn write_incident(&self, table: &Table, one: &OwedOne) -> Result<Wrote, HealError> {
        let held = table
            .lock()
            .get(&one.id)
            .map(|i| incident_body(i).map(|body| (body, state_of(i))));
        let Some(held) = held else {
            return self.write_end(one);
        };
        let (body, state) = held?;
        let mut w = Write::new(Kind::Incident, one.id.as_str(), state, &body)?;
        if one.stands {
            if let Some(old) = self.raw(Kind::Incident, one.id.as_str())? {
                w = w.keeping(&old.body);
            }
        }
        let seq = self.put(&w)?;
        let mut table = table.lock();
        // changed meanwhile: its new mark belongs to the write that follows
        let same = table
            .get(&one.id)
            .is_some_and(|i| incident_body(i).is_ok_and(|now| now == body));
        if !same {
            return Ok(Wrote::Changed);
        }
        if let Ok(seq) = u64::try_from(seq) {
            let _ = table.stamp_seq(&one.id, seq);
        }
        Ok(Wrote::Done)
    }

    fn write_end(&self, one: &OwedOne) -> Result<Wrote, HealError> {
        let id = one.id.as_str();
        let raw = self.raw(Kind::Incident, id)?;
        let whole = raw
            .zip(one.end.as_ref())
            .and_then(|(raw, end)| ended(&raw.body, end));
        let w = whole.and_then(|whole| Write::new(Kind::Incident, id, "closed", &whole).ok());
        match w {
            Some(w) => self.put(&w).map(|_| Wrote::Done),
            None => Ok(Wrote::Lost),
        }
    }
}

fn read_page<T, U>(page: Page<T>, read: impl Fn(&T) -> Option<U>) -> HealPage<U> {
    let rows = page.items.len();
    let items: Vec<U> = page.items.iter().filter_map(read).collect();
    HealPage {
        unreadable: rows - items.len(),
        items,
        next_after_seq: page.next_after_seq,
    }
}

// ---------------------------------------------------------------- J7: the ring

/// `heal/` in `state/heal/journal.jsonl` (0600, at most [`RING_MAX`] bytes), one JSON line a write:
/// a record's `{seq, ns, id, state, body}` (the line Layer 8's import reads), a stream entry's
/// `{seq, stream, body}` (which it passes over). A later line of a record replaces the earlier. A
/// full ring drops the replaced lines, then what §4.2 lets go in its order, and counts those in
/// J3's marker, a record line the import passes over (its `seq`s are the ring's own); a line that
/// still finds no room is refused as `full`. A removed newest record leaves its number as a bare
/// `{seq}`, so no run gives it again (J4). Every call reads the file: nothing of it stays in memory.
struct Ring {
    root: PathBuf,
    /// One write at a time.
    write: Mutex<()>,
    /// The last read failed: a link in the file's place, or a file longer than [`RING_READ_MAX`],
    /// left as it is.
    unreadable: AtomicBool,
}

#[derive(Deserialize)]
struct Line<'a> {
    seq: Option<i64>,
    ns: Option<String>,
    id: Option<String>,
    state: Option<String>,
    stream: Option<String>,
    #[serde(borrow)]
    body: &'a RawValue,
}

/// The number of a removed newest line.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Number {
    seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Record(String, String),
    Stream(String),
}

/// One line of the file, whatever it holds.
struct HeldLine {
    span: Range<usize>,
    seq: i64,
    /// `None`: no line of a record or a stream. It is kept until its turn to be dropped.
    of: Option<(Key, String, Vec<u8>)>,
}

impl HeldLine {
    fn key(&self) -> Option<&Key> {
        self.of.as_ref().map(|(key, ..)| key)
    }

    /// When §4.2 lets it go: one that is no line of a record or a stream first, one of a namespace
    /// or a state this build does not know never (Layer 8's rule for an undeclared one).
    fn reclaim(&self) -> Reclaim {
        match &self.of {
            None => Reclaim::Step(1),
            Some((Key::Stream(_), ..)) => Reclaim::Step(AUDIT_STEP),
            Some((Key::Record(ns, _), state, _)) => Kind::ALL
                .iter()
                .filter(|k| k.ns() == ns)
                .map(|k| k.reclaim(state))
                .find(|r| *r != Reclaim::Never)
                .unwrap_or(Reclaim::Never),
        }
    }
}

/// When a live line goes, its incident looked up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    Never,
    Step(u8),
    /// With that line, its incident's: never while that one is open.
    With(usize),
}

/// The turn of each of `lines` (§4.2, J3); `written` is the record whose new line follows them.
fn turns(lines: &[&HeldLine], written: Option<&Key>) -> Vec<Turn> {
    #[derive(Deserialize)]
    struct Of {
        incident_id: Value,
    }
    let ns = Kind::Incident.ns();
    let incidents: HashMap<&str, usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| match l.key() {
            Some(Key::Record(of, id)) if of == ns => Some((id.as_str(), i)),
            _ => None,
        })
        .collect();
    let with_incident = |body: &[u8]| match serde_json::from_slice::<Of>(body) {
        Ok(Of {
            incident_id: Value::Null,
        }) => Turn::Step(1),
        Ok(Of {
            incident_id: Value::String(id),
        }) => match incidents.get(id.as_str()) {
            Some(i) => Turn::With(*i),
            None if written == Some(&Key::Record(ns.to_string(), id)) => Turn::Never,
            None => Turn::Step(1),
        },
        // it does not say whose it is
        _ => Turn::Never,
    };
    let turn = |l: &&HeldLine| match (l.reclaim(), &l.of) {
        (Reclaim::Step(n), _) => Turn::Step(n),
        (Reclaim::WithIncident, Some((.., body))) => with_incident(body),
        _ => Turn::Never,
    };
    lines.iter().map(turn).collect()
}

#[derive(Default)]
struct Held {
    bytes: Vec<u8>,
    lines: Vec<HeldLine>,
    /// The highest `seq` given.
    last: i64,
}

impl Held {
    fn read(bytes: Vec<u8>) -> Held {
        /// No `seq` of a line passes it: a foreign one cannot use the numbers up.
        const SEQ_MAX: i64 = 1 << 53;
        let mut lines = Vec::new();
        let (mut at, mut last) = (0, 0i64);
        for line in bytes.split(|b| *b == b'\n') {
            let span = at..at + line.len();
            at = span.end + 1;
            if line.is_empty() {
                continue;
            }
            // the file's order is the order: a number that does not rise is not taken
            let rises = |seq: i64| seq > last && seq < SEQ_MAX;
            if let Ok(Number { seq }) = serde_json::from_slice(line) {
                last = if rises(seq) { seq } else { last };
                continue;
            }
            let parsed = serde_json::from_slice::<Line<'_>>(line).ok();
            let seq = parsed.as_ref().and_then(|l| l.seq);
            let of = parsed.and_then(|l| {
                let key = match (l.stream, l.ns, l.id) {
                    (Some(stream), None, None) => Key::Stream(stream),
                    (None, Some(ns), Some(id)) => Key::Record(ns, id),
                    _ => return None,
                };
                let state = match &key {
                    Key::Stream(_) => String::new(),
                    Key::Record(..) => l.state?,
                };
                Some((key, state, l.body.get().as_bytes().to_vec()))
            });
            last = seq.filter(|s| rises(*s)).unwrap_or(last + 1);
            lines.push(HeldLine {
                span,
                seq: last,
                of,
            });
        }
        Held { bytes, lines, last }
    }

    /// The lines no later line replaces, oldest first.
    fn live(&self) -> Vec<&HeldLine> {
        let mut seen = HashSet::new();
        let mut live: Vec<&HeldLine> = self
            .lines
            .iter()
            .rev()
            .filter(|l| match &l.of {
                Some((key @ Key::Record(..), ..)) => seen.insert(key),
                _ => true,
            })
            .collect();
        live.reverse();
        live
    }

    /// The file again, of the live lines but `without`'s, cut to at most `room` bytes in §4.2's
    /// reclaim order, the oldest first in each step; longer where what never goes is longer. With
    /// it J3's marker, when something was dropped for room: the old one is then not among the lines.
    fn cut(&self, room: usize, without: Option<&Key>) -> (Vec<u8>, Option<Marker>) {
        let mut lines = self.live();
        lines.retain(|l| without.is_none() || l.key() != without);
        let turns = turns(&lines, without);
        let mut with: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, turn) in turns.iter().enumerate() {
            if let Turn::With(incident) = turn {
                with.entry(*incident).or_default().push(i);
            }
        }
        let mut size: usize = lines.iter().map(|l| l.span.len() + 1).sum();
        let mut gone = vec![false; lines.len()];
        for step in 1..=4 {
            for (i, turn) in turns.iter().enumerate() {
                if size > room && *turn == Turn::Step(step) {
                    for i in with.remove(&i).into_iter().flatten().chain([i]) {
                        gone[i] = true;
                        size -= lines[i].span.len() + 1;
                    }
                }
            }
        }
        let marker_key = Key::Record(MARKER_NS.to_string(), MARKER_ID.to_string());
        let is_marker = |l: &HeldLine| l.key() == Some(&marker_key);
        let dropped = || {
            let lines = lines.iter().zip(&gone);
            lines.filter(|(l, gone)| **gone && l.of.is_some())
        };
        let marker = dropped().map(|(l, _)| l.seq).max().map(|through| {
            let held = lines.iter().find(|l| is_marker(l));
            let held = held.and_then(|l| Marker::from_body(&l.of.as_ref()?.2));
            Marker {
                through_seq: held.map_or(through, |m| m.through_seq.max(through)),
                records: held
                    .map_or(0, |m| m.records)
                    .saturating_add(dropped().count() as u64),
            }
        });
        let mut out = Vec::with_capacity(size);
        for (l, gone) in lines.iter().zip(&gone) {
            if !gone && !(marker.is_some() && is_marker(l)) {
                out.extend_from_slice(&self.bytes[l.span.clone()]);
                out.push(b'\n');
            }
        }
        (out, marker)
    }
}

/// J3's marker as a record line, in the shape Layer 8's reclaim gives its own.
fn marker_line(seq: i64, marker: Marker) -> Vec<u8> {
    let line = json!({
        "seq": seq, "ns": MARKER_NS, "id": MARKER_ID, "state": MARKER_STATE,
        "body": {
            "schema": 1,
            "pruned_through_seq": marker.through_seq,
            "records": marker.records,
        },
    });
    format!("{line}\n").into_bytes()
}

impl Ring {
    fn at(root: &Path) -> Ring {
        Ring {
            root: root.to_path_buf(),
            write: Mutex::new(()),
            unreadable: AtomicBool::new(false),
        }
    }

    fn path(&self) -> PathBuf {
        self.root.join(legacy::RING)
    }

    fn held(&self) -> Result<Held, HealError> {
        let held = match read_regular(&self.path(), RING_READ_MAX as u64) {
            Ok((bytes, _)) => Ok(Held::read(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Held::default()),
            Err(e) => Err(e.into()),
        };
        self.unreadable.store(held.is_err(), Ordering::Relaxed);
        held
    }

    fn put(&self, ns: &str, id: &str, state: &str, body: &[u8]) -> Result<i64, HealError> {
        let _one = lock(&self.write);
        state::blocking(|| self.put_in(&self.held()?, ns, id, state, body))
    }

    fn put_in(
        &self,
        held: &Held,
        ns: &str,
        id: &str,
        state: &str,
        body: &[u8],
    ) -> Result<i64, HealError> {
        #[derive(Serialize)]
        struct Out<'a> {
            seq: i64,
            ns: &'a str,
            id: &'a str,
            state: &'a str,
            body: &'a RawValue,
        }
        let key = Key::Record(ns.to_string(), id.to_string());
        self.write(held, Some(&key), |seq| {
            serde_json::to_vec(&Out {
                seq,
                ns,
                id,
                state,
                body: serde_json::from_slice(body)?,
            })
        })
    }

    fn append(&self, stream: &str, body: &[u8]) -> Result<i64, HealError> {
        #[derive(Serialize)]
        struct Out<'a> {
            seq: i64,
            stream: &'a str,
            body: &'a RawValue,
        }
        let _one = lock(&self.write);
        state::blocking(|| {
            self.write(&self.held()?, None, |seq| {
                serde_json::to_vec(&Out {
                    seq,
                    stream,
                    body: serde_json::from_slice(body)?,
                })
            })
        })
    }

    /// One line more, its `seq` returned: appended, or in a file cut for it. `key` is the record it
    /// replaces the line of.
    fn write(
        &self,
        held: &Held,
        key: Option<&Key>,
        line: impl FnOnce(i64) -> serde_json::Result<Vec<u8>>,
    ) -> Result<i64, HealError> {
        let seq = held.last + 1;
        let mut line = line(seq).map_err(|_| HealError::Invalid("body"))?;
        line.push(b'\n');
        if line.len() > RING_LINE_MAX {
            return Err(HealError::Invalid("body"));
        }
        state::heal::prepare_dir(&state::heal::dir(&self.root))?;
        // a line a crash cut short is ended first, so it takes no other with it
        if held.bytes.last().is_some_and(|b| *b != b'\n') {
            line.insert(0, b'\n');
        }
        if held.bytes.len() + line.len() <= RING_MAX {
            self.extend(held.bytes.len() as u64, &line)?;
        } else {
            let room = RING_KEEP.min(RING_LINE_MAX.saturating_sub(line.len()));
            let (mut whole, pruned) = held.cut(room, key);
            whole.extend_from_slice(line.strip_prefix(b"\n").unwrap_or(&line));
            if let Some(marker) = pruned {
                whole.extend(marker_line(seq + 1, marker));
            }
            if whole.len() > RING_MAX {
                return Err(ServiceError::Full(Class::Heal).into());
            }
            self.replace(&whole)?;
        }
        Ok(seq)
    }

    /// `line` after the `len` bytes the file holds, on disk when this returns; a failed write
    /// leaves the file as it was.
    fn extend(&self, len: u64, line: &[u8]) -> io::Result<()> {
        let path = self.path();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        if meta.permissions().mode() & 0o7777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        if let Err(e) = file.write_all(line).and_then(|()| file.sync_data()) {
            let _ = file.set_len(len);
            return Err(e);
        }
        if len == 0 {
            fsync_dir(&state::heal::dir(&self.root)).map_err(io::Error::other)?;
        }
        Ok(())
    }

    fn replace(&self, whole: &[u8]) -> io::Result<()> {
        atomic_write(&self.path(), whole, 0o600).map_err(io::Error::other)
    }

    fn rows(&self, ns: &str) -> Result<Vec<Raw>, HealError> {
        let held = state::blocking(|| self.held())?;
        let rows = held.live().into_iter().filter_map(|l| match &l.of {
            Some((Key::Record(of, id), state, body)) if of == ns => Some(Raw {
                id: id.clone(),
                seq: l.seq,
                state: state.clone(),
                body: body.clone(),
            }),
            _ => None,
        });
        Ok(rows.collect())
    }

    fn get(&self, ns: &str, id: &str) -> Result<Option<Raw>, HealError> {
        Ok(self.rows(ns)?.into_iter().find(|r| r.id == id))
    }

    fn list(
        &self,
        ns: &str,
        state: Option<&str>,
        after_seq: Option<i64>,
        limit: usize,
    ) -> Result<Page<Raw>, HealError> {
        let mut rows = self.rows(ns)?;
        rows.retain(|r| state.is_none_or(|s| r.state == s));
        page_of(rows, |r| r.seq, after_seq, limit)
    }

    fn read_stream(
        &self,
        stream: &str,
        after_seq: Option<i64>,
        limit: usize,
    ) -> Result<Page<(i64, Vec<u8>)>, HealError> {
        let held = state::blocking(|| self.held())?;
        let entries = held.lines.into_iter().filter_map(|l| match l.of {
            Some((Key::Stream(of), _, body)) if of == stream => Some((l.seq, body)),
            _ => None,
        });
        page_of(entries.collect(), |e| e.0, after_seq, limit)
    }

    fn set_state(&self, ns: &str, id: &str, state: &str) -> Result<Option<i64>, HealError> {
        let _one = lock(&self.write);
        state::blocking(|| {
            let held = self.held()?;
            let body = held.live().into_iter().find_map(|l| match &l.of {
                Some((Key::Record(n, i), _, body)) if n == ns && i == id => Some(body.clone()),
                _ => None,
            });
            match body {
                None => Ok(None),
                Some(body) => self.put_in(&held, ns, id, state, &body).map(Some),
            }
        })
    }

    fn delete(&self, ns: &str, id: &str) -> Result<bool, HealError> {
        let _one = lock(&self.write);
        state::blocking(|| {
            let held = self.held()?;
            let key = Key::Record(ns.to_string(), id.to_string());
            if !held.lines.iter().any(|l| l.key() == Some(&key)) {
                return Ok(false);
            }
            let left = Held::read(held.cut(usize::MAX, Some(&key)).0);
            let mut whole = left.bytes;
            // the number of a removed newest line is not given again (J4)
            if left.last < held.last {
                whole.extend(format!("{{\"seq\":{}}}\n", held.last).into_bytes());
            }
            self.replace(&whole)?;
            Ok(true)
        })
    }
}

/// J9's page of `rows` (in `seq` order).
fn page_of<T>(
    mut rows: Vec<T>,
    seq: impl Fn(&T) -> i64,
    after_seq: Option<i64>,
    limit: usize,
) -> Result<Page<T>, HealError> {
    if limit == 0 {
        return Err(HealError::Invalid("limit"));
    }
    rows.retain(|r| seq(r) > after_seq.unwrap_or(0));
    let more = rows.len() > limit.min(MAX_LIMIT);
    rows.truncate(limit.min(MAX_LIMIT));
    Ok(Page {
        next_after_seq: rows.last().map(&seq).filter(|_| more),
        items: rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::heal::incident::{Closing, NewEvidence, Observed, Occurrence};
    use crate::daemon::state::service::MARKER_NS;
    use crate::daemon::state::{Durability, NodeState};
    use mesh111::keys::ModeS;
    use serde_json::json;
    use std::fs;
    use zeroize::Zeroizing;

    const HASH: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn service(root: &Path) -> StateService {
        let keys = ModeS::new(Zeroizing::new([7u8; 32]), [0x5d; 32]);
        StateService::of(Arc::new(NodeState::new(root, &keys)))
    }

    /// Both backends over a scratch root each.
    fn both() -> [(tempfile::TempDir, HealStore); 2] {
        [true, false].map(|built| {
            let t = tempfile::tempdir().unwrap();
            let s = HealStore::of(built.then(|| service(t.path())), t.path());
            (t, s)
        })
    }

    fn j9(s: &HealStore) -> &StateService {
        match &s.0.backend {
            Backend::Store(s) => s,
            Backend::Ring(_) => panic!("the ring"),
        }
    }

    /// The `n`th id of a kind's family.
    fn id(kind: Kind, n: u8) -> String {
        match kind {
            Kind::Incident => format!("inc-{n:012x}"),
            Kind::Attempt => format!("att-{n:012x}"),
            Kind::Delegation => format!("del-{n:012x}"),
            Kind::Draft => format!("dft-{n:012x}"),
            Kind::Fix => format!("f1{n:062x}"),
            Kind::Author => format!("a1{n:062x}"),
            Kind::StoredReply => format!("b1{n:062x}"),
            Kind::Ledger => format!("c1{n:062x}"),
            Kind::Proposal | Kind::Snapshot => format!("prop-{n:x}-0001"),
        }
    }

    fn write(kind: Kind, n: u8, state: &str) -> Result<Write, HealError> {
        Write::new(kind, &id(kind, n), state, &json!({"state": state, "n": n}))
    }

    fn fp(subject: &str, reason: &str) -> Fingerprint {
        Fingerprint::of(subject, reason).unwrap()
    }

    fn occur(table: &Table, subject: &str, reason: &str) -> IncidentId {
        let once = Occurrence::once(Mark::now(3)).with(NewEvidence::witness_absent());
        match table.lock().observe(fp(subject, reason), once).unwrap() {
            Observed::Opened(id) | Observed::Bumped(id) | Observed::Reopened(id) => id,
            other => panic!("{other:?}"),
        }
    }

    fn did(written: usize, owed: usize) -> Recorded {
        Recorded {
            written,
            owed,
            lost: 0,
        }
    }

    fn all(s: &HealStore) -> HealPage<StoredIncident> {
        s.incidents(None, None, 1000).unwrap()
    }

    fn ring(root: &Path) -> PathBuf {
        root.join(legacy::RING)
    }

    // ------------------------------------------------------------ §4, §4.2

    #[test]
    fn each_kind_is_written_and_listed_in_seq_order() {
        for (_t, s) in both() {
            let ring = matches!(s.0.backend, Backend::Ring(_));
            for kind in Kind::ALL
                .into_iter()
                .filter(|k| !ring || *k != Kind::Proposal)
            {
                // two in every state, the first written again: the last written stands last
                let mut want = Vec::new();
                for (i, state) in kind.states().iter().enumerate() {
                    for n in [2 * i as u8, 2 * i as u8 + 1] {
                        let seq = s.put(&write(kind, n, state).unwrap()).unwrap();
                        want.push((id(kind, n), seq, *state));
                    }
                }
                let first = kind.states()[0];
                let again = s.put(&write(kind, 0, first).unwrap()).unwrap();
                want.remove(0);
                want.push((id(kind, 0), again, first));

                let (mut got, mut after) = (Vec::new(), None);
                loop {
                    let page = s.list(kind, None, after, 3).unwrap();
                    assert_eq!(page.unreadable, 0);
                    got.extend(page.items.into_iter().map(|r| (r.id, r.seq, r.state)));
                    after = page.next_after_seq;
                    if after.is_none() {
                        break;
                    }
                }
                assert_eq!(got, want, "{kind:?}");
                assert!(got.windows(2).all(|w| w[0].1 < w[1].1));
                let one = s.list(kind, Some(first), None, 1000).unwrap();
                assert!(!one.items.is_empty() && one.items.iter().all(|r| r.state == first));

                let row = s.get(kind, &id(kind, 1)).unwrap().unwrap();
                let body: Value = serde_json::from_slice(&row.body).unwrap();
                assert_eq!(body["n"], 1);
                assert!(s.delete(kind, &id(kind, 1)).unwrap());
                assert!(!s.delete(kind, &id(kind, 1)).unwrap());
                assert_eq!(s.get(kind, &id(kind, 1)).unwrap(), None);
            }
        }
    }

    #[test]
    fn a_state_outside_the_table_is_refused_and_nothing_is_written() {
        for (t, s) in both() {
            for kind in Kind::ALL {
                let others = Kind::ALL.iter().flat_map(|k| k.states());
                for state in others.filter(|w| !kind.states().contains(w)) {
                    assert!(matches!(write(kind, 1, state), Err(HealError::State(k)) if k == kind));
                    let set = s.set_state(kind, &id(kind, 1), state);
                    assert!(matches!(set, Err(HealError::State(_))), "{kind:?} {state}");
                    assert!(matches!(
                        s.list(kind, Some(state), None, 1),
                        Err(HealError::State(_))
                    ));
                }
                // §4's spelling, exactly
                for state in ["", "Open", "confirming", MARKER_STATE] {
                    assert!(matches!(write(kind, 1, state), Err(HealError::State(_))));
                    assert_eq!(kind.reclaim(state), Reclaim::Never);
                }
                for bad in [
                    "",
                    "inc-1",
                    "../x",
                    "prop/1",
                    &HASH[1..],
                    &HASH.to_uppercase(),
                ] {
                    let body = json!({"state": kind.states()[0]});
                    let w = Write::new(kind, bad, kind.states()[0], &body);
                    if matches!(kind, Kind::Proposal | Kind::Snapshot) && valid_id(bad) {
                        continue;
                    }
                    assert!(matches!(w, Err(HealError::Id(_))), "{kind:?} {bad}");
                    assert!(matches!(s.get(kind, bad), Err(HealError::Id(_))));
                    assert!(matches!(s.delete(kind, bad), Err(HealError::Id(_))));
                }
            }
            assert_eq!(
                fs::read_dir(t.path()).unwrap().count(),
                0,
                "nothing written"
            );
        }
        // the record and its column agree; a body is an object, in bounds
        let at = |state: &str, body: &Value| {
            Write::new(Kind::Attempt, &id(Kind::Attempt, 1), state, body)
        };
        assert!(at("kept", &json!({"state": "kept"})).is_ok());
        for body in [
            json!({"state": "armed"}),
            json!({}),
            json!([1]),
            json!("kept"),
        ] {
            assert!(
                matches!(at("kept", &body), Err(HealError::Invalid(_))),
                "{body}"
            );
        }
        let long = json!({"state": "kept", "x": "x".repeat(RECORD_BODY_MAX)});
        assert!(matches!(at("kept", &long), Err(HealError::Invalid("body"))));
    }

    #[test]
    fn a_decision_moves_the_state_and_an_incident_is_only_written_whole() {
        for (_t, s) in both() {
            let fix = id(Kind::Fix, 1);
            assert_eq!(s.set_state(Kind::Fix, &fix, "decided").unwrap(), None);
            let seq = s.put(&write(Kind::Fix, 1, "undecided").unwrap()).unwrap();
            let moved = s.set_state(Kind::Fix, &fix, "decided").unwrap().unwrap();
            assert!(moved > seq);
            let row = s.get(Kind::Fix, &fix).unwrap().unwrap();
            assert_eq!((row.seq, row.state), (moved, "decided"));
            for (kind, to) in [(Kind::Incident, "closed"), (Kind::Attempt, "kept")] {
                s.put(&write(kind, 1, kind.states()[0]).unwrap()).unwrap();
                let set = s.set_state(kind, &id(kind, 1), to);
                assert!(matches!(set, Err(HealError::Invalid("state"))));
                let row = s.get(kind, &id(kind, 1)).unwrap().unwrap();
                assert_eq!(row.state, kind.states()[0]);
            }
        }
    }

    #[test]
    fn two_kinds_of_one_namespace_are_told_apart() {
        for (_t, s) in both() {
            for (kind, beside) in [
                (Kind::Fix, Kind::Author),
                (Kind::Delegation, Kind::StoredReply),
            ] {
                assert_eq!(kind.ns(), beside.ns());
                for k in [kind, beside] {
                    s.put(&write(k, 1, k.states()[0]).unwrap()).unwrap();
                }
                for k in [kind, beside] {
                    let page = s.list(k, None, None, 1000).unwrap();
                    let ids: Vec<_> = page.items.iter().map(|r| r.id.clone()).collect();
                    assert_eq!((ids, page.unreadable), (vec![id(k, 1)], 0));
                }
            }
            // an author's record is no fix
            assert_eq!(s.get(Kind::Fix, &id(Kind::Author, 1)).unwrap(), None);
        }
    }

    #[test]
    fn grants_and_the_prune_marker_are_no_kind() {
        let ns: HashSet<_> = Kind::ALL.iter().map(|k| k.ns()).collect();
        assert_eq!(ns.len(), 8);
        assert!(!ns.contains("heal/grants") && !ns.contains(MARKER_NS));
        // §4.2 lets every kind's records be told by their state alone within a namespace
        for a in Kind::ALL {
            for b in Kind::ALL
                .into_iter()
                .filter(|b| *b != a && b.ns() == a.ns())
            {
                assert!(a.states().iter().all(|s| b.state(s).is_none()));
            }
        }
    }

    /// The states, and those never reclaimed, are §4.2's table, row by row; skipped without the
    /// checkout.
    #[test]
    fn the_states_are_the_specs() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../9-evolution/README.md");
        let Ok(spec) = fs::read_to_string(path) else {
            return;
        };
        let quoted = |cell: &str| -> Vec<String> {
            let words = cell.split('`').skip(1).step_by(2);
            words.map(String::from).collect()
        };
        let table: Vec<(String, Vec<String>, Vec<String>)> = spec
            .lines()
            .skip_while(|l| !l.starts_with("| Record (namespace) | Store states |"))
            .skip(2)
            .take_while(|l| l.starts_with('|'))
            .map(|l| {
                let cells: Vec<&str> = l.split('|').collect();
                // the ledger's and the author record's column says `always`, in words or for one
                (
                    quoted(cells[1]).remove(0),
                    quoted(cells[2]),
                    quoted(cells[5]),
                )
            })
            .collect();
        assert_eq!(table.len(), Kind::ALL.len() + 1, "and the audit stream");
        for kind in Kind::ALL {
            let states: Vec<String> = match kind {
                Kind::Ledger => Vec::new(),
                _ => kind.states().iter().map(|s| (*s).to_string()).collect(),
            };
            let row = table
                .iter()
                .find(|(ns, named, _)| ns == kind.ns() && *named == states)
                .unwrap_or_else(|| panic!("{kind:?}"));
            let never = |s: &&&str| kind.reclaim(s) == Reclaim::Never;
            let never: HashSet<&str> = kind.states().iter().filter(never).copied().collect();
            let said: HashSet<&str> = match kind {
                Kind::Author | Kind::Ledger => kind.states().iter().copied().collect(),
                _ => row.2.iter().map(String::as_str).collect(),
            };
            assert_eq!(never, said, "{kind:?}");
            // its order's step 1: an attempt and a decided record never on their own
            let mut steps = kind.states().iter();
            let with = steps.any(|s| kind.reclaim(s) == Reclaim::WithIncident);
            assert_eq!(with, matches!(kind, Kind::Attempt | Kind::Proposal));
        }
    }

    #[test]
    fn a_write_runs_inside_a_transaction_layer_8_opened() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(Some(service(t.path())), t.path());
        let w = write(Kind::Proposal, 1, "undecided").unwrap();
        let store = j9(&s).store();
        let rolled_back = store.write(Durability::Normal, |tx| {
            w.over(&Ops::new(tx))?;
            Err::<(), ServiceError>(ServiceError::NotFound)
        });
        assert!(rolled_back.is_err());
        assert_eq!(s.get(Kind::Proposal, &w.id).unwrap(), None);
        let seq = store
            .write(Durability::Normal, |tx| w.over(&Ops::new(tx)))
            .unwrap();
        assert_eq!(s.get(Kind::Proposal, &w.id).unwrap().unwrap().seq, seq);
    }

    // ------------------------------------------------------------ the audit trail

    fn full_entry() -> AuditEntry {
        AuditEntry {
            proposal_id: Some("prop-187a3b2c4d5e6f71-0002".into()),
            action_hash: Some(HASH.into()),
            probe_result: Some("ok".into()),
            revert_result: Some("restored".into()),
            confirmer: Some(AuditConfirmer::Human),
            ..AuditEntry::now(AuditKind::Kept, AuditBy::Daemon)
        }
    }

    #[test]
    fn an_audit_entry_has_the_specs_shape_and_reads_back() {
        for (_t, s) in both() {
            let bare = AuditEntry::now(AuditKind::RevertBlocked, AuditBy::Human);
            let (a, b) = (s.audit(&bare).unwrap(), s.audit(&full_entry()).unwrap());
            assert!(a < b);
            let page = s.audit_page(None, 1000).unwrap();
            assert_eq!((page.items.len(), page.unreadable), (2, 0));
            assert_eq!(page.items[0], AuditEntry { seq: a, ..bare });
            let got = serde_json::to_value(&page.items[1]).unwrap();
            let at = &page.items[1];
            assert_eq!(
                got,
                json!({
                    "seq": b, "boot_id": at.boot_id, "mono_ms": at.mono_ms, "kind": "kept",
                    "proposal_id": "prop-187a3b2c4d5e6f71-0002", "action_hash": HASH,
                    "probe_result": "ok", "revert_result": "restored", "confirmer": "human",
                    "by": "daemon",
                })
            );
            assert!(at.mono_ms > 0 && !at.boot_id.is_empty());
            // paged by the cursor
            let one = s.audit_page(None, 1).unwrap();
            assert_eq!((one.items[0].seq, one.next_after_seq), (a, Some(a)));
            let two = s.audit_page(one.next_after_seq, 1).unwrap();
            assert_eq!((two.items[0].seq, two.next_after_seq), (b, None));
        }
    }

    #[test]
    fn an_audit_entry_out_of_bounds_is_not_written() {
        for (t, s) in both() {
            type Spoil = fn(&mut AuditEntry);
            let spoils: [Spoil; 8] = [
                |e| e.boot_id = String::new(),
                |e| e.boot_id = "b".repeat(37),
                |e| e.proposal_id = Some("../decisions/x".into()),
                |e| e.proposal_id = Some("p".repeat(129)),
                |e| e.action_hash = Some(HASH.to_uppercase()),
                |e| e.probe_result = Some("x".repeat(65)),
                |e| e.revert_result = Some("ok\u{202e}".into()),
                |e| e.revert_result = Some(String::new()),
            ];
            for (n, spoil) in spoils.into_iter().enumerate() {
                let mut e = full_entry();
                spoil(&mut e);
                assert!(matches!(s.audit(&e), Err(HealError::Invalid(_))), "{n}");
            }
            assert_eq!(fs::read_dir(t.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn an_audit_entry_of_another_release_is_read_or_counted() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(Some(service(t.path())), t.path());
        let written: Value = serde_json::from_slice(&full_entry().body().unwrap()).unwrap();
        assert_eq!(written.get("seq"), None, "the row's");
        let raw = |set: &dyn Fn(&mut Value)| {
            let mut v = written.clone();
            set(&mut v);
            j9(&s).append(AUDIT, v.to_string().as_bytes()).unwrap()
        };
        let kept = raw(&|v| v["later"] = json!({"a": 1}));
        raw(&|v| v["kind"] = json!("exploded"));
        raw(&|v| v["action_hash"] = json!("short"));
        raw(&|v| v["later"] = json!("x".repeat(AUDIT_BODY_MAX)));
        for bytes in [&b"\xff\xfe"[..], b"", b"[]"] {
            j9(&s).append(AUDIT, bytes).unwrap();
        }
        let page = s.audit_page(None, 1000).unwrap();
        assert_eq!((page.items.len(), page.unreadable), (1, 6));
        assert_eq!(page.items[0].seq, kept);
    }

    /// The contract's enums hold the words this module writes; skipped without the checkout.
    #[test]
    fn the_words_are_the_contracts() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../4-interface/api/openapi.yaml");
        let Ok(contract) = fs::read_to_string(path) else {
            return;
        };
        let words = |schema: &str| -> Vec<String> {
            let head = format!("    {schema}: ");
            let line = contract.lines().find(|l| l.starts_with(&head)).unwrap();
            let list = line.split("enum: [").nth(1).unwrap().split(']').next();
            list.unwrap().split(", ").map(String::from).collect()
        };
        fn said<T: Serialize>(all: &[T]) -> Vec<String> {
            let word = |v: &T| {
                serde_json::to_value(v)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            };
            all.iter().map(word).collect()
        }
        use AuditKind::*;
        let kinds = [
            Proposed,
            Accepted,
            Applied,
            Kept,
            Reverted,
            RevertFailed,
            Dismissed,
            Undo,
            FixSent,
            FixReceived,
            Delegated,
            Refused,
            RevertBlocked,
            VouchSent,
        ];
        assert_eq!(said(&kinds), words("AuditKind"));
        let confirmers = [AuditConfirmer::Probe, AuditConfirmer::Human];
        assert_eq!(said(&confirmers), words("AuditConfirmer"));
        assert_eq!(said(&[AuditBy::Human, AuditBy::Daemon]), words("AuditBy"));
        use StoreState::*;
        let states = [Open, Full, Unavailable, Journal];
        assert_eq!(said(&states), words("RepairsStoreState"));
        assert_eq!(Kind::Incident.states(), words("IncidentState"));
        assert_eq!(Kind::Attempt.states(), words("AttemptState"));
    }

    // ------------------------------------------------------------ the incidents

    #[test]
    fn an_incident_is_one_write_a_transition_and_reads_back_whole() {
        for (_t, s) in both() {
            let table = Table::default();
            let agent = occur(&table, "agent", "child_exit");
            assert_eq!(s.record(&table, std::slice::from_ref(&agent)), did(1, 0));
            let opened = all(&s).items[0].seq;
            // nothing changed, nothing written
            assert_eq!(s.record(&table, &[]), Recorded::default());
            assert_eq!(all(&s).items[0].seq, opened);
            occur(&table, "agent", "child_exit");
            s.record(&table, &[agent.clone(), agent.clone()]);
            let bumped = all(&s).items[0].seq;
            assert_eq!(bumped, opened + 1, "one write");
            let how = Closing::SelfRecovered;
            table.lock().close(&agent, how, Mark::now(9)).unwrap();
            // found by its mark alone, whoever closed it
            s.record(&table, &[]);

            let page = all(&s);
            assert_eq!((page.items.len(), page.unreadable), (1, 0));
            let read = &page.items[0];
            assert_eq!(read.seq, bumped + 1);
            let held = table.lock().get(&agent).unwrap().clone();
            let json = |i: &Incident| serde_json::to_value(i).unwrap();
            assert_eq!(json(&read.incident), json(&held), "the seqs included");
            let seqs = [held.opened(), held.last(), held.closed().unwrap()].map(Mark::seq);
            assert_eq!(seqs.map(|s| s as i64), [opened, bumped, bumped + 1]);
            assert_eq!(read.basis.as_ref(), Some(held.basis()));
            assert!(s.incidents(Some("open"), None, 9).unwrap().items.is_empty());

            // and a table takes it back
            let mut next = Incidents::new();
            let id = held.id();
            s.incident(id).unwrap().unwrap().adopt(&mut next).unwrap();
            assert_eq!(next.get(id).unwrap().basis(), held.basis());
        }
    }

    #[test]
    fn the_incidents_held_in_memory_are_written_when_the_store_opens() {
        let t = tempfile::tempdir().unwrap();
        // `node/` is a file: the open fails, for a reason a later use may not meet
        fs::write(t.path().join("node"), b"").unwrap();
        let s = HealStore::of(Some(service(t.path())), t.path());
        assert!(s.may_file(), "not tried yet");
        let table = Table::default();
        let first = occur(&table, "agent", "child_exit");
        assert_eq!(s.record(&table, std::slice::from_ref(&first)), did(0, 1));
        let unavailable = StoreStatus {
            state: StoreState::Unavailable,
            reason: Some("open_failed"),
        };
        assert_eq!(s.status(), unavailable);
        assert!(!s.may_file());
        // one the caller did not name (the start facts')
        occur(&table, "111d", "unclean_exit");
        assert_eq!(s.record(&table, &[]).owed, 2);
        // a change that moves no mark is owed too
        table.lock().mark_degraded(&first).unwrap();
        assert_eq!(s.record(&table, std::slice::from_ref(&first)).owed, 2);

        fs::remove_file(t.path().join("node")).unwrap();
        // the owed alone open nothing
        assert_eq!(s.record(&table, &[]), did(0, 2));
        assert!(!t.path().join("node").exists());
        // a use by anyone does, and the next call writes them
        s.audit(&full_entry()).unwrap();
        assert_eq!(s.record(&table, &[]), did(2, 0));
        assert_eq!(s.status().state, StoreState::Open);
        let page = all(&s);
        assert_eq!(page.items.len(), 2);
        for i in &page.items {
            let table = table.lock();
            let held = table.get(i.incident.id()).unwrap();
            assert_eq!(held.last().seq() as i64, i.seq);
            assert_eq!(i.basis.as_ref(), Some(held.basis()));
        }
        assert_eq!(s.record(&table, &[]), Recorded::default());
    }

    #[test]
    fn a_new_incident_opens_the_store_with_the_ones_before_it() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("node"), b"").unwrap();
        let s = HealStore::of(Some(service(t.path())), t.path());
        let table = Table::default();
        occur(&table, "agent", "child_exit");
        assert_eq!(s.record(&table, &[]).owed, 1);
        fs::remove_file(t.path().join("node")).unwrap();
        occur(&table, "model", "child_exit");
        assert_eq!(s.record(&table, &[]), did(2, 0));
    }

    #[test]
    fn with_no_key_nothing_is_written_and_the_incidents_stay_in_memory() {
        let t = tempfile::tempdir().unwrap();
        let store = NodeState::without_key(t.path(), "no identity is loaded");
        let s = HealStore::of(Some(StateService::of(Arc::new(store))), t.path());
        let table = Table::default();
        let id = occur(&table, "agent", "child_exit");
        assert_eq!(s.record(&table, std::slice::from_ref(&id)), did(0, 1));
        assert_eq!(s.status().reason, Some("no_key"));
        assert!(!s.may_file());
        let put = s.put(&write(Kind::Fix, 1, "undecided").unwrap());
        assert!(put.is_err_and(|e| e.is_held()));
        assert!(table.lock().get(&id).unwrap().is_open());
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 0, "no ring either");
    }

    #[test]
    fn a_full_class_holds_the_incidents_until_it_has_room() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(Some(service(t.path())), t.path());
        let table = Table::default();
        let id = occur(&table, "agent", "child_exit");
        s.record(&table, &[]);
        j9(&s).set_full(Class::Heal, true);
        let full = StoreStatus {
            state: StoreState::Full,
            reason: Some("heal_full"),
        };
        assert_eq!(s.status(), full);
        assert!(!s.may_file());
        occur(&table, "agent", "child_exit");
        assert_eq!(s.record(&table, std::slice::from_ref(&id)), did(0, 1));
        assert_eq!(s.incident(&id).unwrap().unwrap().incident.count(), 1);
        j9(&s).set_full(Class::Heal, false);
        assert_eq!(s.record(&table, &[]), did(1, 0));
        assert_eq!(s.incident(&id).unwrap().unwrap().incident.count(), 2);
    }

    #[test]
    fn a_record_of_another_release_keeps_what_this_one_does_not_know() {
        for (_t, s) in both() {
            let table = Table::default();
            let id = occur(&table, "agent", "child_exit");
            s.record(&table, &[]);
            let row = s.get(Kind::Incident, id.as_str()).unwrap().unwrap();
            let mut body: Value = serde_json::from_slice(&row.body).unwrap();
            body["later"] = json!({"since": "a later release"});
            s.put(&Write::new(Kind::Incident, id.as_str(), "open", &body).unwrap())
                .unwrap();
            assert_eq!(s.incident(&id).unwrap().unwrap().incident.count(), 1);

            occur(&table, "agent", "child_exit");
            s.record(&table, &[]);
            let row = s.get(Kind::Incident, id.as_str()).unwrap().unwrap();
            let now: Value = serde_json::from_slice(&row.body).unwrap();
            assert_eq!(now["later"], body["later"]);
            assert_eq!(now["count"], 2, "what it knows is this one's");
        }
        // any record written whole again; what does not parse, or finds no room, changes nothing
        let w =
            |body: &Value| Write::new(Kind::Ledger, &id(Kind::Ledger, 1), LEDGER, body).unwrap();
        let new = w(&json!({"applied": 2}));
        let kept = new.clone().keeping(br#"{"applied":1,"later":[1]}"#);
        let kept: Value = serde_json::from_slice(&kept.body).unwrap();
        assert_eq!(kept, json!({"applied": 2, "later": [1]}));
        let long = |n: usize| json!({"later": "x".repeat(n)}).to_string().into_bytes();
        for old in [&b"\xff"[..], b"[1]", &long(RECORD_BODY_MAX - 14)] {
            assert_eq!(new.clone().keeping(old).body, new.body);
        }
    }

    #[test]
    fn a_record_that_does_not_hold_together_is_counted_and_left() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(Some(service(t.path())), t.path());
        let table = Table::default();
        let good = occur(&table, "agent", "child_exit");
        s.record(&table, &[]);
        let row = s.get(Kind::Incident, good.as_str()).unwrap().unwrap();
        let good_body: Value = serde_json::from_slice(&row.body).unwrap();
        let raw = |n: u8, state: &str, body: &[u8]| {
            j9(&s)
                .put("heal/incidents", &id(Kind::Incident, n), state, body)
                .unwrap();
        };
        let named = |n: u8| {
            let mut v = good_body.clone();
            v["id"] = json!(id(Kind::Incident, n));
            v
        };
        raw(1, "open", b"{");
        raw(2, "open", named(9).to_string().as_bytes()); // another's record
        raw(3, "closed", named(3).to_string().as_bytes()); // its column says otherwise
        raw(4, "snoozed", named(4).to_string().as_bytes()); // a later state
        let mut long = named(5);
        long["later"] = json!("x".repeat(RECORD_BODY_MAX));
        raw(5, "open", long.to_string().as_bytes());
        j9(&s)
            .put("heal/incidents", "not-ours", "open", b"{}")
            .unwrap();
        // its basis alone is out of bounds: the record stands on its JSON
        let mut based = named(6);
        based["fingerprint"]["subject"] = json!("model");
        based["evidence"] = json!([]);
        based["basis"]["satisfied"] = json!(["NOT A CAUSE"]);
        raw(6, "open", based.to_string().as_bytes());

        let page = all(&s);
        assert_eq!((page.items.len(), page.unreadable), (2, 6));
        let mut next = Incidents::new();
        for i in page.items {
            i.adopt(&mut next).unwrap();
        }
        assert_eq!(next.len(), 2);
        for n in [1, 4] {
            let bad = IncidentId::parse(&id(Kind::Incident, n)).unwrap();
            assert!(matches!(s.incident(&bad), Err(HealError::Unreadable(_))));
        }
        assert_eq!(
            s.list(Kind::Incident, Some("open"), None, 9)
                .unwrap()
                .unreadable,
            2
        );
        let rows = j9(&s)
            .list("heal/incidents", None, None, 1000)
            .unwrap()
            .items;
        assert_eq!(rows.len(), 8, "none removed");
    }

    #[test]
    fn a_fingerprints_record_is_found_the_last_written_first() {
        for (_t, s) in both() {
            assert!(s.incident_of(&fp("agent", "child_exit")).unwrap().is_none());
            let (run1, run2) = (Table::default(), Table::default());
            for table in [&run1, &run2] {
                occur(table, "model", "child_exit");
                occur(table, "agent", "child_exit");
                s.record(table, &[]);
            }
            let want = run2
                .lock()
                .find(&fp("model", "child_exit"))
                .unwrap()
                .id()
                .clone();
            let found = s.incident_of(&fp("model", "child_exit")).unwrap().unwrap();
            assert_eq!(found.incident.id(), &want);
            assert!(s
                .incident_of(&fp("transport", "child_exit"))
                .is_ok_and(|i| i.is_none()));
        }
    }

    /// The lookup before each occurrence of a fingerprint the table does not hold costs one read of
    /// the whole namespace a run, then what was written since.
    #[test]
    fn a_lookup_reads_the_incidents_once_and_then_only_what_is_new() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(Some(service(t.path())), t.path());
        let table = Table::default();
        let agent = occur(&table, "agent", "child_exit");
        let model = occur(&table, "model", "child_exit");
        s.record(&table, &[]);
        let of = |subject: &str| s.incident_of(&fp(subject, "child_exit")).unwrap();
        assert_eq!(of("model").unwrap().incident.id(), &model);
        assert!(of("transport").is_none());
        // a row changed beneath its `seq` shows who reads it again
        let body = s.get(Kind::Incident, agent.as_str()).unwrap().unwrap().body;
        let body = String::from_utf8(body).unwrap();
        let other = body.replace("\"subject\":\"agent\"", "\"subject\":\"transport\"");
        let layer = |s: &str| fp(s, "child_exit").layer().to_string();
        let other = other.replace(
            &format!("\"layer\":{}", layer("agent")),
            &format!("\"layer\":{}", layer("transport")),
        );
        let moved = Row {
            id: agent.as_str().into(),
            seq: 1,
            state: "open",
            body: other.clone().into_bytes(),
        };
        assert!(StoredIncident::read(&moved).is_some(), "it is one");
        j9(&s)
            .store()
            .write(Durability::Normal, |w| -> Result<(), ServiceError> {
                let set = "UPDATE records SET body = ?1 WHERE id = ?2";
                let to = rusqlite::params![other.as_bytes(), agent.as_str()];
                assert_eq!(w.tx().execute(set, to).map_err(StateError::from)?, 1);
                Ok(())
            })
            .unwrap();
        assert!(of("transport").is_none(), "nothing read twice");
        assert!(of("agent").is_none(), "nor taken for what it is no more");
        // what is written since is seen, whoever wrote it
        let row = moved;
        j9(&s)
            .put("heal/incidents", &row.id, row.state, &row.body)
            .unwrap();
        assert_eq!(of("transport").unwrap().incident.id(), &agent);
        // and one reclaimed, or no longer readable, is none
        assert!(s.delete(Kind::Incident, agent.as_str()).unwrap());
        assert!(of("transport").is_none());
        j9(&s)
            .put("heal/incidents", model.as_str(), "open", b"{}")
            .unwrap();
        assert!(of("model").is_none());
        // a table of this run writes on, and is found
        occur(&table, "model", "child_exit");
        s.record(&table, &[]);
        assert_eq!(of("model").unwrap().incident.count(), 2);
    }

    /// Fill the table with `n` open incidents of components' own.
    fn crowd(table: &Table, n: usize) {
        for i in 0..n {
            let fp = Fingerprint::component(&format!("c{i}"), "child_exit").unwrap();
            let once = Occurrence::once(Mark::now(5));
            let did = table.lock().observe(fp, once).unwrap();
            assert!(matches!(did, Observed::Opened(_)));
        }
    }

    #[test]
    fn a_closed_incident_the_table_dropped_still_ends_in_the_store() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(Some(service(t.path())), t.path());
        let table = Table::default();
        let agent = occur(&table, "agent", "child_exit");
        s.record(&table, &[]);
        let row = s.get(Kind::Incident, agent.as_str()).unwrap().unwrap();
        let mut body: Value = serde_json::from_slice(&row.body).unwrap();
        body["later"] = json!(1);
        s.put(&Write::new(Kind::Incident, agent.as_str(), "open", &body).unwrap())
            .unwrap();

        // no room for its end, and none in the table once 64 more came
        j9(&s).set_full(Class::Heal, true);
        occur(&table, "agent", "child_exit");
        let (how, at) = (Closing::Dismissed, Mark::now(9));
        table.lock().close(&agent, how, at).unwrap();
        let dismissed = table.lock().get(&agent).unwrap().clone();
        assert_eq!(s.record(&table, &[]), did(0, 1));
        crowd(&table, 64);
        assert!(table.lock().get(&agent).is_none(), "dropped");
        assert_eq!(s.record(&table, &[]), did(0, 65));
        // it recurs before the write: read as it ended, a dismissal is not undone (§14.2)
        let same = |read: &StoredIncident| {
            assert_eq!(read.incident.outcome(), dismissed.outcome());
            assert_eq!(read.incident.count(), 2);
            assert_eq!(read.incident.dismissed(), dismissed.dismissed());
            assert_eq!(
                read.incident.closed().map(Mark::tick),
                dismissed.closed().map(Mark::tick)
            );
            assert_eq!(read.basis.as_ref(), Some(dismissed.basis()));
        };
        let agent_fp = fp("agent", "child_exit");
        same(&s.incident_of(&agent_fp).unwrap().unwrap());
        assert_eq!(s.incidents(Some("open"), None, 9).unwrap().items.len(), 1);

        j9(&s).set_full(Class::Heal, false);
        assert_eq!(s.record(&table, &[]), did(65, 0));
        assert_eq!(s.record(&table, &[]), Recorded::default());
        let row = s.get(Kind::Incident, agent.as_str()).unwrap().unwrap();
        assert_eq!(row.state, "closed");
        let body: Value = serde_json::from_slice(&row.body).unwrap();
        assert_eq!(body["later"], 1);
        let next = HealStore::of(Some(j9(&s).clone()), t.path());
        same(&next.incident_of(&agent_fp).unwrap().unwrap());
    }

    #[test]
    fn a_closed_incident_never_written_is_counted_when_the_table_drops_it() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(Some(service(t.path())), t.path());
        let table = Table::default();
        s.audit(&full_entry()).unwrap();
        j9(&s).set_full(Class::Heal, true);
        let agent = occur(&table, "agent", "child_exit");
        assert_eq!(s.record(&table, &[]), did(0, 1));
        let how = Closing::SelfRecovered;
        table.lock().close(&agent, how, Mark::now(9)).unwrap();
        assert_eq!(s.record(&table, &[]), did(0, 1));
        crowd(&table, 64);
        let lost = Recorded {
            lost: 1,
            ..did(0, 64)
        };
        assert_eq!(s.record(&table, &[]), lost);
        assert_eq!(s.record(&table, &[]), did(0, 64), "once");
        j9(&s).set_full(Class::Heal, false);
        assert_eq!(s.record(&table, &[]), did(64, 0));
        assert!(s.incident(&agent).unwrap().is_none());
    }

    // ------------------------------------------------------------ J7

    #[test]
    fn under_j7_the_ring_holds_heal_and_no_proposal_is_filed() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(None, t.path());
        let journal = json!({"state": "journal", "reason": "not_built"});
        assert_eq!(serde_json::to_value(s.status()).unwrap(), journal);
        assert!(!s.may_file());
        let table = Table::default();
        let id = occur(&table, "agent", "child_exit");
        assert_eq!(s.record(&table, &[]), did(1, 0));
        let before = fs::read(ring(t.path())).unwrap();
        let filed = s.put(&write(Kind::Proposal, 1, "undecided").unwrap());
        assert!(matches!(filed, Err(HealError::NotBuilt)));
        assert_eq!(fs::read(ring(t.path())).unwrap(), before, "no line of it");
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&ring(t.path())), 0o600);
        assert_eq!(mode(ring(t.path()).parent().unwrap()), 0o700);
        assert!(!t.path().join("node").exists());
        // the next run reads it
        let next = HealStore::of(None, t.path());
        assert_eq!(next.incident(&id).unwrap().unwrap().incident.count(), 1);
    }

    #[test]
    fn the_ring_stays_within_its_bound_and_drops_the_oldest() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(None, t.path());
        let len = || fs::metadata(ring(t.path())).unwrap().len();
        let fill = |n: u8, x: usize| {
            let body = json!({"n": n, "x": "x".repeat(x)});
            let w = Write::new(Kind::Fix, &id(Kind::Fix, n), "sent", &body);
            s.put(&w.unwrap()).unwrap()
        };
        // one record written over and over, then many: replaced lines go before any other
        let (oldest, mut last) = (fill(0, 10), 0);
        let mut cuts = 0;
        for _ in 0..30 {
            let was = len();
            last = fill(1, 60_000);
            cuts += u32::from(len() < was);
            assert!(len() <= RING_MAX as u64);
        }
        assert!(cuts > 0, "the bound was met");
        let page = s.list(Kind::Fix, None, None, 1000).unwrap();
        let seqs: Vec<i64> = page.items.iter().map(|r| r.seq).collect();
        assert_eq!(seqs, [oldest, last]);
        for n in 2..40 {
            last = fill(n, 60_000);
            assert!(len() <= RING_MAX as u64);
        }
        let page = s.list(Kind::Fix, None, None, 1000).unwrap();
        assert!(page.items.len() > 4 && page.items.len() < 20);
        assert_eq!(page.items.last().unwrap().seq, last);
        let ids: Vec<_> = page.items.iter().map(|r| r.id.clone()).collect();
        let from = 40 - ids.len() as u8;
        assert_eq!(
            ids,
            (from..40).map(|n| id(Kind::Fix, n)).collect::<Vec<_>>()
        );
        // a line that fits beside nothing takes the ring alone, one that never fits is refused
        fill(50, RING_MAX - 1000);
        assert!(len() <= RING_MAX as u64);
        let body = json!({"x": "x".repeat(MAX_BODY - 20)});
        let w = Write::new(Kind::Fix, &id(Kind::Fix, 51), "sent", &body).unwrap();
        assert!(matches!(s.put(&w), Err(HealError::Invalid("body"))));
        assert_eq!(s.list(Kind::Fix, None, None, 9).unwrap().items.len(), 1);
    }

    /// J3 under J7: the bound never takes an open incident or an undecided record.
    #[test]
    fn a_full_ring_drops_in_the_specs_order_and_never_what_is_open() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(None, t.path());
        let put = |kind: Kind, n: u8, state: &str, x: usize| {
            let body = json!({"state": state, "x": "x".repeat(x)});
            s.put(&Write::new(kind, &id(kind, n), state, &body).unwrap())
        };
        let held = |kind: Kind, n: u8| s.get(kind, &id(kind, n)).unwrap().is_some();
        // the oldest: what never goes, then one line of each step, the last to go first
        put(Kind::Incident, 1, "open", 10).unwrap();
        put(Kind::Attempt, 1, "revert_blocked", 10).unwrap();
        put(Kind::Author, 1, "high_water", 10).unwrap();
        let mut later = fs::read(ring(t.path())).unwrap();
        for (ns, id) in [("heal/fixes", "x1"), ("heal/later", "x2")] {
            let line = json!({"seq": 9, "ns": ns, "id": id, "state": "shelved", "body": {}});
            later.extend_from_slice(format!("{line}\n").as_bytes());
        }
        fs::write(ring(t.path()), later).unwrap();
        put(Kind::Snapshot, 1, "kept", 200_000).unwrap();
        s.audit(&full_entry()).unwrap();
        put(Kind::Fix, 1, "decided", 200_000).unwrap();
        put(Kind::Incident, 2, "closed", 100_000).unwrap();
        // each cut leaves half the ring, so a step goes only when those before it were not enough
        put(Kind::Draft, 1, "open", 300_000).unwrap();
        put(Kind::Draft, 2, "open", 260_000).unwrap();
        assert!(!held(Kind::Incident, 2) && !held(Kind::Fix, 1));
        assert!(held(Kind::Snapshot, 1));
        assert_eq!(s.audit_page(None, 9).unwrap().items.len(), 1);
        put(Kind::Draft, 3, "open", 300_000).unwrap();
        assert!(!held(Kind::Snapshot, 1));
        assert!(s.audit_page(None, 9).unwrap().items.is_empty());

        // the open alone fill it: the next is refused, nothing is lost for it
        let was = fs::read(ring(t.path())).unwrap();
        assert!(put(Kind::Draft, 4, "open", 300_000).is_err_and(|e| e.is_held()));
        assert_eq!(fs::read(ring(t.path())).unwrap(), was);
        let open = [
            (Kind::Incident, 1),
            (Kind::Attempt, 1),
            (Kind::Author, 1),
            (Kind::Draft, 1),
            (Kind::Draft, 2),
            (Kind::Draft, 3),
        ];
        assert!(open.into_iter().all(|(kind, n)| held(kind, n)));
        let text = String::from_utf8(was).unwrap();
        assert_eq!(text.matches("shelved").count(), 2, "another release's");
        // one written again takes its own line's place, and one that is done makes room
        put(Kind::Draft, 1, "open", 310_000).unwrap();
        s.set_state(Kind::Draft, &id(Kind::Draft, 1), "exported")
            .unwrap();
        put(Kind::Draft, 4, "open", 300_000).unwrap();
        assert!(!held(Kind::Draft, 1) && held(Kind::Draft, 4));
        assert!(fs::metadata(ring(t.path())).unwrap().len() <= RING_MAX as u64);
    }

    /// J3: "a prune leaves one marker record in `heal/`", the ring's cut too.
    #[test]
    fn a_cut_of_the_ring_leaves_one_marker() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(None, t.path());
        let fill = |s: &HealStore, n: u8, x: usize| {
            let body = json!({"x": "x".repeat(x)});
            s.put(&Write::new(Kind::Fix, &id(Kind::Fix, n), "sent", &body).unwrap())
                .unwrap()
        };
        let marker = || {
            let text = fs::read_to_string(ring(t.path())).unwrap();
            assert!(text.len() <= RING_MAX);
            let lines: Vec<&str> = text.lines().filter(|l| l.contains(MARKER_NS)).collect();
            assert!(lines.len() < 2, "one");
            lines.first().map(|l| {
                let line: Value = serde_json::from_str(l).unwrap();
                assert_eq!(
                    (&line["id"], &line["state"]),
                    (&json!("marker"), &json!("marker"))
                );
                Marker::from_body(line["body"].to_string().as_bytes()).unwrap()
            })
        };
        // lines replaced are no prune
        for _ in 0..12 {
            fill(&s, 0, 150_000);
        }
        assert_eq!(marker(), None);
        let first = s.list(Kind::Fix, None, None, 9).unwrap().items[0].seq;
        let audit = s.audit(&full_entry()).unwrap();
        // no record, nor counted as one
        let mut bytes = fs::read(ring(t.path())).unwrap();
        bytes.extend_from_slice(b"[]\n");
        fs::write(ring(t.path()), bytes).unwrap();
        let second = fill(&s, 1, 700_000);
        // no room beside it for any other line, but for the marker's
        let third = fill(&s, 2, RING_LINE_MAX - 200);
        let all_but_the_last = Marker {
            through_seq: second,
            records: 3,
        };
        assert!(first < audit);
        assert_eq!(marker(), Some(all_but_the_last));
        // over every cut so far, another run's too; the cut's line and its marker are in order
        let next = HealStore::of(None, t.path());
        let three = fill(&next, 3, 500_000);
        let four = fill(&next, 4, 500_000);
        assert!(four > three);
        let both = Marker {
            through_seq: third,
            records: 4,
        };
        assert_eq!(marker(), Some(both));
        assert_eq!(
            next.get(Kind::Fix, &id(Kind::Fix, 4)).unwrap().unwrap().seq,
            four
        );
        assert!(fill(&next, 4, 10) > four);
        let worst = Marker {
            through_seq: i64::MIN,
            records: u64::MAX,
        };
        assert!(marker_line(i64::MIN, worst).len() <= RING_MARKER_MAX);
        // and the import leaves it: its numbers are the ring's
        let service = service(t.path());
        legacy::import(t.path(), service.store());
        assert!(!ring(t.path()).exists());
        assert!(service.get(MARKER_NS, MARKER_ID).unwrap().is_none());
    }

    /// §4.2 step 1, J3: "an attempt goes only with its closed incident".
    #[test]
    fn the_ring_drops_an_attempt_only_with_its_closed_incident() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(None, t.path());
        let inc = |n: u8, state: &str| {
            let body = json!({"state": state});
            s.put(&Write::new(Kind::Incident, &id(Kind::Incident, n), state, &body).unwrap())
                .unwrap();
        };
        let attempt = |n: u8, of: Value| {
            let mut body = json!({"state": "kept", "incident_id": of});
            if of == json!("none said") {
                body = json!({"state": "kept"});
            }
            s.put(&Write::new(Kind::Attempt, &id(Kind::Attempt, n), "kept", &body).unwrap())
                .unwrap();
        };
        let held = |kind: Kind| -> Vec<u8> {
            (1..=9)
                .filter(|n| s.get(kind, &id(kind, *n)).unwrap().is_some())
                .collect()
        };
        let draft = |n: u8, x: usize| {
            let body = json!({"x": "x".repeat(x)});
            s.put(&Write::new(Kind::Draft, &id(Kind::Draft, n), "open", &body).unwrap())
        };
        attempt(1, json!(id(Kind::Incident, 1)));
        attempt(2, json!(id(Kind::Incident, 2)));
        attempt(3, Value::Null);
        attempt(4, json!(id(Kind::Incident, 9)));
        attempt(5, json!("none said"));
        attempt(6, json!(id(Kind::Incident, 3)));
        inc(1, "open");
        inc(2, "closed");
        inc(3, "closed");
        // the cut comes with the write that opens the third again
        let len = || fs::metadata(ring(t.path())).unwrap().len() as usize;
        draft(1, RING_MAX - len() - 120).unwrap();
        assert!(len() > RING_MAX - 60 && held(Kind::Attempt).len() == 6);
        inc(3, "open");
        assert_eq!(held(Kind::Incident), [1, 3]);
        assert_eq!(held(Kind::Attempt), [1, 5, 6]);
    }

    /// A step stops at the room it needed: a closed incident that stays keeps its attempts.
    #[test]
    fn an_attempt_of_a_closed_incident_that_stays_is_kept() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(None, t.path());
        let long = "x".repeat(100_000);
        for n in 1..=2 {
            let body = json!({"state": "kept", "incident_id": id(Kind::Incident, n)});
            s.put(&Write::new(Kind::Attempt, &id(Kind::Attempt, n), "kept", &body).unwrap())
                .unwrap();
        }
        for n in 1..=2 {
            let body = json!({"state": "closed", "x": long});
            s.put(&Write::new(Kind::Incident, &id(Kind::Incident, n), "closed", &body).unwrap())
                .unwrap();
        }
        for (n, x) in [(1, 400_000), (2, 500_000)] {
            let body = json!({"x": "x".repeat(x)});
            s.put(&Write::new(Kind::Draft, &id(Kind::Draft, n), "open", &body).unwrap())
                .unwrap();
        }
        let held = |kind: Kind, n: u8| s.get(kind, &id(kind, n)).unwrap().is_some();
        assert!(!held(Kind::Incident, 1) && !held(Kind::Attempt, 1));
        assert!(held(Kind::Incident, 2) && held(Kind::Attempt, 2));
    }

    #[test]
    fn a_full_ring_owes_an_incident_and_asks_again_with_the_next_change() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(None, t.path());
        let body = json!({"x": "x".repeat(RING_MAX - 400)});
        let draft = id(Kind::Draft, 1);
        s.put(&Write::new(Kind::Draft, &draft, "open", &body).unwrap())
            .unwrap();
        let table = Table::default();
        occur(&table, "agent", "child_exit");
        assert_eq!(s.record(&table, &[]).owed, 1);
        assert!(s.delete(Kind::Draft, &draft).unwrap());
        assert_eq!(s.record(&table, &[]).owed, 1, "no try at a mere wake");
        occur(&table, "model", "child_exit");
        assert_eq!(s.record(&table, &[]), did(2, 0));
    }

    #[test]
    fn a_line_cut_short_or_foreign_costs_only_itself() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(None, t.path());
        let a = s.put(&write(Kind::Ledger, 1, LEDGER).unwrap()).unwrap();
        let mut bytes = fs::read(ring(t.path())).unwrap();
        for foreign in [
            &b"\xff\n"[..],
            b"[]\n{\"ns\":\"heal/ledger\"}\n",
            // a number that would use the rest up, one of the wrong type
            b"{\"seq\":9223372036854775807,\"stream\":\"heal/audit\",\"body\":{}}\n",
            b"{\"seq\":\"1\",\"stream\":\"heal/audit\",\"body\":{}}\n",
            b"{\"seq\":99,\"ns\":\"heal/ledger\",\"id\":\"c1",
        ] {
            bytes.extend_from_slice(foreign);
        }
        fs::write(ring(t.path()), &bytes).unwrap();
        let b = s.put(&write(Kind::Ledger, 2, LEDGER).unwrap()).unwrap();
        assert!(b > a && b < 100, "{b}");
        let page = s.list(Kind::Ledger, None, None, 1000).unwrap();
        let seqs: Vec<i64> = page.items.iter().map(|r| r.seq).collect();
        assert_eq!(seqs, [a, b]);
        assert_eq!(s.audit_page(None, 9).unwrap().unreadable, 1);
        assert!(
            fs::read(ring(t.path())).unwrap().starts_with(&bytes),
            "left as they are"
        );
    }

    /// J4: `seq` orders the records, across the runs too.
    #[test]
    fn a_removed_newest_number_is_not_given_again() {
        let t = tempfile::tempdir().unwrap();
        let mut last = 0;
        for _ in 0..3 {
            // a run each
            let s = HealStore::of(None, t.path());
            for n in 1..=2 {
                let seq = s.put(&write(Kind::Ledger, n, LEDGER).unwrap()).unwrap();
                assert!(seq > last, "{seq} after {last}");
                last = seq;
            }
            assert!(s.delete(Kind::Ledger, &id(Kind::Ledger, 1)).unwrap());
            assert!(s.delete(Kind::Ledger, &id(Kind::Ledger, 2)).unwrap());
        }
        let left = fs::read_to_string(ring(t.path())).unwrap();
        assert_eq!(left, format!("{{\"seq\":{last}}}\n"), "one number, no pile");
        // no record, for a reader or for the import; a foreign one that does not rise is nothing
        let far = format!("{left}{{\"seq\":3}}\n{{\"seq\":{}}}\n", i64::MAX);
        fs::write(ring(t.path()), far).unwrap();
        let s = HealStore::of(None, t.path());
        let page = s.list(Kind::Ledger, None, None, 9).unwrap();
        assert_eq!((page.items.len(), page.unreadable), (0, 0));
        let seq = s.put(&write(Kind::Ledger, 1, LEDGER).unwrap()).unwrap();
        assert_eq!(seq, last + 1);
        let service = service(t.path());
        let report = legacy::import(t.path(), service.store());
        assert_eq!((report.records, report.passed_over), (1, 3));
    }

    #[test]
    fn a_link_or_a_longer_file_in_the_rings_place_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let s = HealStore::of(None, t.path());
        let w = write(Kind::Ledger, 1, LEDGER).unwrap();
        s.put(&w).unwrap();
        let elsewhere = t.path().join("elsewhere");
        fs::rename(ring(t.path()), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, ring(t.path())).unwrap();
        let was = fs::read(&elsewhere).unwrap();
        assert!(matches!(s.put(&w), Err(HealError::Ring(_))));
        assert!(matches!(s.get(w.kind, &w.id), Err(HealError::Ring(_))));
        assert_eq!(fs::read(&elsewhere).unwrap(), was);
        assert_eq!(s.status().reason, Some("journal_unreadable"));
        assert_eq!(s.status().state, StoreState::Journal);
        fs::remove_file(ring(t.path())).unwrap();
        fs::write(ring(t.path()), vec![b'\n'; RING_READ_MAX + 1]).unwrap();
        let table = Table::default();
        let agent = occur(&table, "agent", "child_exit");
        occur(&table, "model", "child_exit");
        assert_eq!(s.record(&table, &[]), did(0, 2));
        assert!(lock(&s.0.owed).said_failed, "in the log, once");
        assert_eq!(s.status().reason, Some("journal_unreadable"));
        fs::remove_file(ring(t.path())).unwrap();
        assert_eq!(s.record(&table, &[agent]), did(2, 0));
        assert!(!lock(&s.0.owed).said_failed);
        assert_eq!(s.status().reason, Some("not_built"));
    }

    /// A release with another bound left it so: the next write brings it within this one's.
    #[test]
    fn a_ring_longer_than_the_bound_is_read_and_cut_by_the_next_write() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(ring(t.path()).parent().unwrap()).unwrap();
        let long = "x".repeat(100_000);
        let mut text = String::new();
        let mut line = |seq: i64, kind: Kind, n: u8, state: &str, body: Value| {
            let ns = kind.ns();
            let line =
                json!({"seq": seq, "ns": ns, "id": id(kind, n), "state": state, "body": body});
            text.push_str(&format!("{line}\n"));
        };
        line(1, Kind::Draft, 1, "open", json!({}));
        for n in 2..=20 {
            line(i64::from(n), Kind::Fix, n, "decided", json!({"x": long}));
        }
        assert!(text.len() > RING_MAX && text.len() < RING_READ_MAX);
        fs::write(ring(t.path()), &text).unwrap();
        let s = HealStore::of(None, t.path());
        assert_eq!(s.list(Kind::Fix, None, None, 1000).unwrap().items.len(), 19);
        assert_eq!(s.status().reason, Some("not_built"));
        let table = Table::default();
        occur(&table, "agent", "child_exit");
        assert_eq!(s.record(&table, &[]), did(1, 0));
        assert!(fs::metadata(ring(t.path())).unwrap().len() <= RING_MAX as u64);
        assert!(s.get(Kind::Draft, &id(Kind::Draft, 1)).unwrap().is_some());
        let newest = s.get(Kind::Fix, &id(Kind::Fix, 20)).unwrap();
        assert_eq!(newest.unwrap().seq, 20);
    }

    /// The seam with Layer 8's import (§2.5): the store, once built, takes every record line and
    /// the adapter reads the records on; the audit lines are passed over.
    #[test]
    fn layer_8s_import_takes_the_rings_records() {
        let t = tempfile::tempdir().unwrap();
        let j7 = HealStore::of(None, t.path());
        let table = Table::default();
        let inc = occur(&table, "agent", "child_exit");
        j7.record(&table, &[]);
        occur(&table, "agent", "child_exit");
        j7.record(&table, &[]);
        j7.put(&write(Kind::Author, 1, "high_water").unwrap())
            .unwrap();
        j7.audit(&full_entry()).unwrap();

        let service = service(t.path());
        let report = legacy::import(t.path(), service.store());
        assert_eq!((report.records, report.passed_over), (3, 1));
        assert!(!ring(t.path()).exists());
        let s = HealStore::of(Some(service), t.path());
        let read = s.incident(&inc).unwrap().unwrap();
        assert_eq!(read.incident.count(), 2);
        assert_eq!(
            read.basis.as_ref(),
            Some(table.lock().get(&inc).unwrap().basis())
        );
        assert!(s.get(Kind::Author, &id(Kind::Author, 1)).unwrap().is_some());
        let audit = s.audit_page(None, 9).unwrap();
        assert_eq!((audit.items.len(), audit.unreadable), (0, 0));
    }
}
