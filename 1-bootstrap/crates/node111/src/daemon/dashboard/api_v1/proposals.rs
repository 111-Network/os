//! `GET /api/v1/proposals?status=open|decided|all` · `GET /proposals/{id}` ·
//! `POST /proposals/{id}/decision` (spec §10, `Proposal` / `Decision` schemas).
//!
//! Storage (Layer 8, `os/8-storage/README.md` §2.4; row D7): both records live in the node-state
//! store ([`crate::daemon::state`]), encrypted, and are read from it only.
//! - `agent/proposals` — the bytes `111-agent` wrote (`{schema,id,node_id,task_id,
//!   kind,title,body,created_at}`, no status), taken from its spool
//!   (`<root>/agent/proposals/<id>.json`, [`crate::daemon::state::spool`]) by the sweep every
//!   route here runs before it answers (§2.4 rule 2). Untrusted input still: a record that does
//!   not parse is skipped with one stderr line. `kind` must be one of the contract's [`KINDS`]:
//!   a file of an unknown kind stays in the spool, in no list and no event, and `GET
//!   /proposals/{id}` / a decision on it answer `502 upstream_error` naming the value (the agent
//!   wrote something the contract does not allow).
//! - `agent/decisions` — `{schema:1, decision, at, applied?}`, written only through J9's
//!   `decision_begin`, `decision_complete` and `decision_reopen` (§2.4 rule 5; [`begin`],
//!   [`complete`], [`reopen`] here, which Layer 6's applier calls too; the first two in one
//!   transaction for a decision with nothing to apply, [`decide`]); Layer 9 consumes it. A
//!   proposal is `decided` iff its decision record exists; `decision.applied` is shown as stored.
//!   While a proposal's file of an older release stands (row D8's import keeps it for a revert),
//!   the record is written beside it as that release's `decisions/<id>.json` too, before the action
//!   ([`legacy::keep_decision`]): a revert never reads it open.
//!
//! With the store unavailable (§2.2 rule 8) the decision route answers `503 store_unavailable` and
//! applies nothing, and the proposals stay in the spool: the list is empty and `GET /proposals/{id}`
//! answers `404` with the reason as its `detail` (the contract gives neither GET a 503; `GET
//! /storage`'s `node_state` names the reason too).
//!
//! Every `{id}` is checked against `^[A-Za-z0-9_-]{1,128}$` before any path is
//! built; an id that fails can name no proposal, so it answers `404`.
//!
//! **`kind: message`** (Layer 5 §17, task F2): accepting a message proposal
//! is applied, not just recorded — the A1 body contract (`"to: " + 64
//! lowercase hex + "\n\n" + text`) is parsed, the node-id stamp must name
//! this node, the recipient must be an accepted contact, then the fabric
//! queues the message ([`crate::daemon::fabric::proposal`]). The decision
//! record carries an additive `applied` field and is written **twice**: first
//! `applied: {pending: true}` before the send, then `applied: {message_id}`
//! after the store committed the message. The record on disk is the guard:
//! a proposal whose record exists reads decided, so after a crash, a failed
//! finalise or a restart a retried accept answers `409 already_decided` — a
//! half-applied proposal stays visibly `pending`, it is never sent a
//! second time. A refused send removes the pending record (the proposal
//! stays open; the user may dismiss it); the cheap checks run before
//! anything is written. Every decision on a message proposal (accept or
//! dismiss) is serialized under one async lock and refused to the agent's
//! bearer (`401`: deciding is the human's act, §17), so a proposal is never
//! sent twice and never sent after being dismissed.
//!
//! **Layer 6 kinds** (`os/6-transport/README.md` §8, §9, §12, §13; bodies
//! parsed by [`crate::daemon::fabric::proposal`]). `KINDS` grows to eight (Layer 7: nine, `relay`; Layer 8: ten, `storage`).
//! Accepting one is applied like `message`, under the same lock, with the
//! same record discipline (`applied: {pending: true}` first, the result
//! after, a refusal before anything ran removes the pending record and the
//! proposal stays open), and only after the proposal's node-id stamp names
//! this node:
//! - `bridge_message`: the targets (`fc-` ids, or 111 contacts by node id)
//!   and the verbatim text run the **same validation as `POST
//!   /messages/fanout`** (a preview first, nothing written). A consent gate
//!   (`ham_unconfirmed`, `uplink_off` on an uplinked channel) answers `409
//!   consent_required` with `consent` {text, hash} and the per-target report;
//!   the UI shows the text and repeats the decision with `accept_warning` =
//!   the hash, which records that confirmation (by this session) and the
//!   validation runs again (one gate per round). An oversize target, or a
//!   channel the user switched off, is `409` with the report. Then the send
//!   group is queued through the bridge core: `applied: {group_id, items}`.
//! - `bridge_edge`: the edge-enable round-trip of `POST /bridge/edges` (the
//!   warning as it reads now; `accept_warning` must echo its hash); `applied:
//!   {edge_id}`.
//! - `device`: the device core's applier (`devices::applier`, C4) takes the
//!   whole proposal — `ApplierRequest::from_body` (the closed vocabulary; a
//!   body that is not the one JSON object is `502 upstream_error`, an action
//!   outside it `409 unsupported_action`) and `devices::applier::apply`
//!   (every action dry-run first; the pending record, then per action
//!   snapshot → apply → probe → keep or revert; the one-shots `identify` —
//!   the acceptance is the consent — and `service.restart`, `409
//!   not_supervised` for a child 111d does not supervise). The applier writes
//!   the decision record itself; this file does not also decide it. The loop
//!   runs in a task of its own that the handler awaits
//!   (`devices::applier::apply_detached`, V5-1): a client that goes away
//!   mid-apply never leaves a change unreverted or a record pending. Without
//!   an applier in ext (the device core not wired) a device proposal is `409
//!   unsupported_action` and stays open.
//!
//! - `relay` (Layer 7 §13.2, row D10): the body is one JSON object `{"why": string,
//!   "actions": [Action]}` from the closed vocabulary `gateway.enable {carrier, mode}`,
//!   `hub.pair {}`, `carrier.flush {}` (row A1's writer); `presence.interval` is refused `409
//!   unsupported_action` before any transport check (§2.4), and so is a name outside the
//!   vocabulary; a body that is not that shape is `502 upstream_error`
//!   (`relay7::parse_relay_body`). Acceptance runs the routes' own validation, consent and
//!   refusal paths (`relay7::prepare_relay`: `gateway.enable` is the `PATCH /relay/settings`
//!   plan with the decision's `accept_warning`, so a consent gate answers `409
//!   consent_required` and the human repeats the decision with the hash; `carrier.flush` meets
//!   the flush route's refusals; `hub.pair` needs the hub role and only opens the pairing
//!   screen), nothing written until all pass; then the pending record, the write and the flush
//!   (`relay7::apply_relay`), `applied: {actions, flush_started?}`. A refusal on the way leaves
//!   the proposal open.
//!
//! The agent's bearer never decides (the global write gate, `401`).
//!
//! Events: a recorded decision publishes `event: proposal` with the
//! `SseProposal` shape plus the new `decision` (`{id,title,kind,created_at,
//! decision:{decision,at}}`, never its `applied`) so other open tabs refetch. The relay's events
//! subscriber publishes the same shape with `decision: null` for a new proposal
//! ([`summary`]).

use super::relay::{state_service, store_unavailable};
use super::{ApiRouter, ApiState, Problem};
use crate::daemon::components::consent::{ConsentRequired, ProblemWith};
use crate::daemon::state::legacy;
use crate::daemon::state::service::{
    Ops, ServiceError, StateService, DECIDED, DECISIONS_NS, PROPOSALS_NS,
};
use crate::daemon::state::spool::{self, UNDECIDED};
use crate::daemon::state::{Durability, StateError};
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path as FsPath;
use std::sync::Arc;
use time::OffsetDateTime;

/// List cap (newest first).
pub const MAX_LIST: usize = 200;
/// `Proposal.kind` (contract enum; Layer 6 adds three, §10; Layer 7 adds `relay`, `7-relay/README.md`
/// §13.2, the ninth; Layer 8 adds `storage`, `8-storage/README.md` §16.4, the tenth).
pub const KINDS: [&str; 10] = [
    "diagnose",
    "propose",
    "patch",
    "chat",
    "message",
    "bridge_message",
    "bridge_edge",
    "device",
    "relay",
    "storage",
];
/// Layer 8 §16.4: a storage proposal (quota and dataset actions).
pub const STORAGE_KIND: &str = "storage";
/// `Proposal.kind` of a message the agent proposes (§17).
pub const MESSAGE_KIND: &str = "message";
/// Layer 6 §9: a text into foreign conversations (and 111 contacts).
pub const BRIDGE_MESSAGE_KIND: &str = "bridge_message";
/// Layer 6 §8: a relay edge.
pub const BRIDGE_EDGE_KIND: &str = "bridge_edge";
/// Layer 6 §12: device actions (incl. the `identify` / `service.restart` one-shots).
pub const DEVICE_KIND: &str = "device";
/// Layer 7 §13.2: relay actions (`gateway.enable`, `hub.pair`, `carrier.flush`).
pub const RELAY_KIND: &str = super::relay7::RELAY_KIND;
/// Largest spool file read (bodies are model-written markdown).
const MAX_FILE: u64 = 1 << 20;

// One statement each, so a proposal and its decision are read at one moment: a reclaim (which takes
// both, §4.4) never leaves a decided proposal reading open. Each list walks the (`ns`, `state`,
// `seq`) index from its newest end. A proposal is `undecided` until its decision is recorded; one
// whose state write was lost still reads by its decision record.

/// One proposal: its body and its decision's.
const ONE: &str = "SELECT p.body, d.body FROM records p \
                   LEFT JOIN records d ON d.ns = ?2 AND d.id = p.id \
                   WHERE p.ns = ?1 AND p.id = ?3";
/// The newest `?3` with no decision.
const OPEN: &str = "SELECT p.id, p.body, d.body, p.seq FROM records p \
                    LEFT JOIN records d ON d.ns = ?2 AND d.id = p.id \
                    WHERE p.ns = ?1 AND p.state = 'undecided' AND d.id IS NULL \
                    ORDER BY p.seq DESC LIMIT ?3";
/// The newest `?3` with one.
const DECIDED_ONLY: &str = "SELECT p.id, p.body, d.body, p.seq AS seq FROM records p \
                    JOIN records d ON d.ns = ?2 AND d.id = p.id \
                    WHERE p.ns = ?1 AND p.state = 'undecided' \
                    UNION ALL SELECT p.id, p.body, d.body, p.seq FROM records p \
                    JOIN records d ON d.ns = ?2 AND d.id = p.id \
                    WHERE p.ns = ?1 AND p.state = 'decided' \
                    ORDER BY seq DESC LIMIT ?3";
/// The newest `?3`.
const EVERY: &str = "SELECT p.id, p.body, d.body, p.seq AS seq FROM records p \
                    LEFT JOIN records d ON d.ns = ?2 AND d.id = p.id \
                    WHERE p.ns = ?1 AND p.state = 'undecided' \
                    UNION ALL SELECT p.id, p.body, d.body, p.seq FROM records p \
                    LEFT JOIN records d ON d.ns = ?2 AND d.id = p.id \
                    WHERE p.ns = ?1 AND p.state = 'decided' \
                    ORDER BY seq DESC LIMIT ?3";

/// `^[A-Za-z0-9_-]{1,128}$` — proposal ids (`prop-…`), conversation ids.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What `111-agent` writes (extra fields ignored; additive evolution).
#[derive(Debug, Clone, Deserialize)]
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

/// A recorded decision (`decision` is `accepted` | `dismissed`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionRec {
    pub decision: String,
    pub at: String,
    /// `Proposal.decision.applied` (Layer 8 §16.2): as the record holds it, `{pending: true}`
    /// while an apply runs, then its result; absent when there was nothing to apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<Value>,
}

/// The `Proposal` contract shape.
#[derive(Debug, Clone, Serialize)]
pub struct Proposal {
    pub schema: u32,
    pub id: String,
    pub node_id: Option<String>,
    pub task_id: Option<String>,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub created_at: String,
    pub decision: Option<DecisionRec>,
}

impl Proposal {
    /// The `event: proposal` payload (`SseProposal` + `decision`, without its `applied`).
    pub fn event(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "kind": self.kind,
            "created_at": self.created_at,
            "decision": self.decision.as_ref().map(|d| json!({"decision": d.decision, "at": d.at})),
        })
    }

    fn sort_key(&self) -> (OffsetDateTime, &str) {
        let at = OffsetDateTime::parse(
            &self.created_at,
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap_or(OffsetDateTime::UNIX_EPOCH);
        (at, self.id.as_str())
    }
}

fn is_decision(d: &str) -> bool {
    matches!(d, "accepted" | "dismissed")
}

/// Read a small regular file (a symlink is never followed, an oversize file is refused before a
/// byte is read), as the sweep opens it (`N/state/spool.rs`).
fn read_capped(path: &FsPath) -> std::io::Result<Option<String>> {
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path);
    let file = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    if meta.len() > MAX_FILE {
        return Err(std::io::Error::other(format!(
            "larger than {MAX_FILE} bytes"
        )));
    }
    let mut text = String::new();
    file.take(MAX_FILE).read_to_string(&mut text)?;
    Ok(Some(text))
}

/// Why a present proposal cannot be served.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unusable {
    /// Unreadable, unparsable, or misnamed; or its decision record is.
    Broken(String),
    /// Parsed, but `kind` is not in [`KINDS`] (the value, verbatim).
    Kind(String),
}

impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unusable::Broken(e) => f.write_str(e),
            Unusable::Kind(k) => write!(f, "unknown kind {k:?}"),
        }
    }
}

/// `what` does not parse: the parser's line and column, never the content it read (§2.4 rule 6: the
/// store's copy is the encrypted one).
fn unread(what: &str, e: &serde_json::Error) -> Unusable {
    let (line, column) = (e.line(), e.column());
    Unusable::Broken(format!(
        "{what} does not parse (line {line}, column {column})"
    ))
}

/// The bytes the agent wrote for `id`, parsed; undecided.
fn parse(id: &str, bytes: &[u8]) -> Result<Proposal, Unusable> {
    let f: ProposalFile = serde_json::from_slice(bytes).map_err(|e| unread("it", &e))?;
    if f.id != id {
        return Err(Unusable::Broken("its id does not match its name".into()));
    }
    if !KINDS.contains(&f.kind.as_str()) {
        return Err(Unusable::Kind(f.kind));
    }
    Ok(Proposal {
        decision: None,
        schema: f.schema,
        id: f.id,
        node_id: f.node_id,
        task_id: f.task_id,
        kind: f.kind,
        title: f.title,
        body: f.body,
        created_at: f.created_at,
    })
}

/// A stored proposal and its decision record. A decision that does not read makes the proposal
/// unusable: it is never shown undecided (fail closed).
fn parse_row(id: &str, body: &[u8], decision: Option<&[u8]>) -> Result<Proposal, Unusable> {
    let mut p = parse(id, body)?;
    if let Some(bytes) = decision {
        let d: DecisionRec =
            serde_json::from_slice(bytes).map_err(|e| unread("its decision record", &e))?;
        if !is_decision(&d.decision) {
            return Err(Unusable::Broken("its decision is unknown".into()));
        }
        p.decision = Some(d);
    }
    Ok(p)
}

/// The kind of a spool file the sweep left because this release does not know it: the one thing a
/// file still answers for ([`KINDS`], module doc).
fn unknown_kind_in_spool(root: &FsPath, id: &str) -> Option<String> {
    let text = read_capped(&spool::Kind::Proposal.path(root, id)).ok()??;
    match parse(id, text.as_bytes()) {
        Err(Unusable::Kind(kind)) => Some(kind),
        _ => None,
    }
}

/// `503 store_unavailable` for a store that does not open (§2.2 rule 8), else `500` as `title`.
fn store_problem(e: &ServiceError, title: &str) -> Problem {
    match e {
        ServiceError::State(StateError::Unavailable(r)) => store_unavailable(r.to_string()),
        e => {
            Problem::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", title).detail(e.to_string())
        }
    }
}

/// The node-state store the routes read; `503 store_unavailable` when none was started.
fn service(api: &ApiState) -> Result<StateService, Problem> {
    state_service(api).ok_or_else(|| store_unavailable("The node-state store was not started."))
}

/// Whether `p` is [`store_unavailable`]'s, which the two GETs do not answer (module doc).
fn is_unavailable(p: &Problem) -> bool {
    p.code == "store_unavailable"
}

/// One proposal by id, with its decision: `Ok(None)` when there is none (a stored one that does not
/// read is logged and reads as absent), an unknown kind `502 upstream_error` naming it.
pub fn get_one(svc: &StateService, id: &str) -> Result<Option<Proposal>, Problem> {
    if !valid_id(id) {
        return Ok(None);
    }
    let row = svc.store().read(|c| {
        c.prepare_cached(ONE)?
            .query_row(params![PROPOSALS_NS, DECISIONS_NS, id], |r| {
                let decision: Option<Vec<u8>> = r.get(1)?;
                Ok((r.get::<_, Vec<u8>>(0)?, decision))
            })
            .optional()
            .map_err(StateError::from)
    });
    let row = row.map_err(|e| store_problem(&e.into(), "The proposals could not be read."))?;
    let Some((body, decision)) = row else {
        return Ok(None);
    };
    match parse_row(id, &body, decision.as_deref()) {
        Ok(p) => Ok(Some(p)),
        Err(Unusable::Kind(kind)) => {
            eprintln!("111 proposals: {id} has unknown kind {kind:?}");
            Err(bad_kind(id, &kind))
        }
        Err(e) => {
            eprintln!("111 proposals: skipping {id}: {e}");
            Ok(None)
        }
    }
}

/// One proposal for a route (§2.4 rule 2): the spool under `root` swept into the store, then
/// [`get_one`]; one the sweep left for its kind is `502 upstream_error` naming it.
fn get_swept(svc: &StateService, root: &FsPath, id: &str) -> Result<Option<Proposal>, Problem> {
    spool::sweep_with(svc, root);
    let found = get_one(svc, id)?;
    if found.is_none() && valid_id(id) {
        if let Some(kind) = unknown_kind_in_spool(root, id) {
            eprintln!("111 proposals: {id}.json has unknown kind {kind:?}");
            return Err(bad_kind(id, &kind));
        }
    }
    Ok(found)
}

fn bad_kind(id: &str, kind: &str) -> Problem {
    Problem::new(
        StatusCode::BAD_GATEWAY,
        "upstream_error",
        "The local AI agent wrote a proposal this dashboard cannot show.",
    )
    .detail(format!(
        "proposal {id} has kind {kind:?}; expected one of {}",
        KINDS.join(", ")
    ))
}

/// The `event: proposal` payload for `id` (events subscriber), if the store holds it readable.
pub fn summary(svc: &StateService, id: &str) -> Option<Value> {
    get_one(svc, id).ok().flatten().map(|p| p.event())
}

/// List filter (`status` query).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    Open,
    Decided,
    All,
}

impl StatusFilter {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "open" => Some(StatusFilter::Open),
            "decided" => Some(StatusFilter::Decided),
            "all" => Some(StatusFilter::All),
            _ => None,
        }
    }

    fn sql(self) -> &'static str {
        match self {
            StatusFilter::Open => OPEN,
            StatusFilter::Decided => DECIDED_ONLY,
            StatusFilter::All => EVERY,
        }
    }
}

/// The stored proposals matching `filter`: the newest [`MAX_LIST`] by `seq` (the store's one order,
/// J4), shown newest first by `created_at` (then id). Writes nothing; one that does not read is
/// logged and left out.
pub fn list(svc: &StateService, filter: StatusFilter) -> Result<Vec<Proposal>, Problem> {
    let read = svc.store().read(|c| {
        let mut st = c.prepare_cached(filter.sql())?;
        let mut rows = st.query(params![PROPOSALS_NS, DECISIONS_NS, MAX_LIST as i64])?;
        let mut out: Vec<Proposal> = Vec::new();
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let body: Vec<u8> = r.get(1)?;
            let decision: Option<Vec<u8>> = r.get(2)?;
            match parse_row(&id, &body, decision.as_deref()) {
                Ok(p) => out.push(p),
                Err(e) => eprintln!("111 proposals: skipping {id}: {e}"),
            }
        }
        Ok::<_, StateError>(out)
    });
    let mut out = read.map_err(|e| store_problem(&e.into(), "The proposals could not be read."))?;
    out.sort_by(|a, b| b.sort_key().cmp(&a.sort_key()));
    Ok(out)
}

fn rfc3339_now() -> String {
    OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into())
}

/// Mark the proposal's record `state` ([`UNDECIDED`], or [`DECIDED`]: one a reclaim may take, §4.4).
/// Written whatever the class's state, as the decision calls are; no such record: nothing.
fn mark(svc: &StateService, id: &str, state: &str) -> Result<(), ServiceError> {
    svc.store()
        .write(Durability::Normal, |w| {
            Ops::new(w).set_state(PROPOSALS_NS, id, state)
        })
        .map(drop)
}

/// Why [`begin`] recorded no decision: nothing is to be applied.
#[derive(Debug)]
pub enum BeginError {
    /// The store refused ([`ServiceError::AlreadyDecided`] a second decision).
    Store(ServiceError),
    /// An older release's file of the decision could not be written ([`legacy::keep_decision`]).
    Kept(String),
}

impl From<ServiceError> for BeginError {
    fn from(e: ServiceError) -> Self {
        BeginError::Store(e)
    }
}

impl From<StateError> for BeginError {
    fn from(e: StateError) -> Self {
        BeginError::Store(e.into())
    }
}

impl std::fmt::Display for BeginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BeginError::Store(e) => e.fmt(f),
            BeginError::Kept(why) => write!(f, "its file for an older release: {why}"),
        }
    }
}

/// §2.4 rule 5, J9 `decision_begin`: the record `{schema, decision, at, applied: {pending: true}}`
/// committed before the action; from here a retry is [`ServiceError::AlreadyDecided`]. Both writers
/// of a decision that applies something call it (the routes here, Layer 6's applier). A proposal an
/// older release decided, whose file the import has not taken, is refused the same way
/// ([`legacy::decision_waits`]). Then the record's file for an older release, when one looks for it
/// ([`legacy::keep_decision`]; with none written the record goes again and nothing is applied), and
/// the proposal marked decided, before the decision can complete: a `pending` one is never
/// reclaimed, so no crash between the two leaves an open proposal in a state a reclaim takes.
pub fn begin(svc: &StateService, id: &str, decision: &str) -> Result<DecisionRec, BeginError> {
    let (mut rec, body) = record(svc, id, decision)?;
    svc.decision_begin(id, &body)?;
    rec.applied = Some(json!({ "pending": true }));
    if let Err(why) = legacy::keep_decision(svc, id) {
        reopen(svc, id, &why);
        return Err(BeginError::Kept(why));
    }
    if let Err(e) = mark(svc, id, DECIDED) {
        eprintln!("111 proposals: {id} is decided and stays marked undecided: {e}");
    }
    Ok(rec)
}

/// The decision about to be recorded for `id`, and its record's fields; refused when an older
/// release's waits for the import ([`legacy::decision_waits`]).
fn record(
    svc: &StateService,
    id: &str,
    decision: &str,
) -> Result<(DecisionRec, Value), BeginError> {
    if legacy::decision_waits(svc.store().root(), id) {
        return Err(ServiceError::AlreadyDecided.into());
    }
    let rec = DecisionRec {
        decision: decision.to_string(),
        // display only: no ordering decision reads it
        at: rfc3339_now(),
        applied: None,
    };
    let body = json!({"schema": 1, "decision": rec.decision, "at": rec.at});
    Ok((rec, body))
}

/// A decision with nothing to apply (§2.4 rule 5): what [`begin`] and [`complete`] write, in one
/// `FULL` transaction with the proposal's mark and the older release's file. There is no action for
/// a pending record to guard, so none is ever left: a refused write anywhere in it leaves the
/// proposal open, and so does a crash, unless it falls between that file under `agent/decisions/`
/// and the commit: the next start's import then takes the decision from it.
fn begin_and_complete(
    svc: &StateService,
    id: &str,
    decision: &str,
) -> Result<DecisionRec, BeginError> {
    let (rec, body) = record(svc, id, decision)?;
    let root = svc.store().root();
    let mut kept = false;
    let done = svc.store().write(Durability::Full, |w| {
        let ops = Ops::new(w);
        let held = ops.decide(id, &body)?;
        ops.set_state(PROPOSALS_NS, id, DECIDED)?;
        kept = true;
        legacy::write_decision(root, id, held).map_err(BeginError::Kept)
    });
    if done.is_err() && kept {
        if let Err(why) = legacy::drop_decision(root, id) {
            eprintln!(
                "111 proposals: the decision on {id} was not saved, but its file for an older \
                 release stays: {why}"
            );
        }
    }
    done.map(|()| rec)
}

/// §2.4 rule 5, J9 `decision_complete`: the result replaces the pending `applied`, and in the older
/// release's file, which else reads pending: decided too.
pub fn complete(svc: &StateService, id: &str, applied: &Value) -> Result<(), ServiceError> {
    svc.decision_complete(id, Some(applied))?;
    if let Err(why) = legacy::keep_decision(svc, id) {
        eprintln!("111 proposals: the older release's decision file of {id} stays pending: {why}");
    }
    Ok(())
}

/// §2.4 rule 5, J9 `decision_reopen`: a refusal (`why`) before anything ran removes the pending
/// record, the older release's file and the proposal's mark first; should any of them fail the
/// record stays pending.
pub fn reopen(svc: &StateService, id: &str, why: &str) {
    let done = legacy::drop_decision(svc.store().root(), id).and_then(|()| {
        let undone = mark(svc, id, UNDECIDED).and_then(|()| svc.decision_reopen(id));
        undone.map_err(|e| e.to_string())
    });
    if let Err(e) = done {
        eprintln!("111 proposals: {id} was refused ({why}) but its pending record stays: {e}");
    }
}

/// `409 already_decided`.
fn already_decided(d: Option<&DecisionRec>) -> Problem {
    let p = Problem::new(
        StatusCode::CONFLICT,
        "already_decided",
        "This proposal was already decided.",
    );
    match d {
        Some(d) => p.detail(format!("It was marked {} at {}.", d.decision, d.at)),
        // [`legacy::decision_waits`]
        None => p.detail("An earlier release recorded its decision; the next start imports it."),
    }
}

/// `write` ([`begin`] or [`begin_and_complete`]) for `id` as the routes answer it: the proposal
/// with the decision it recorded. 404 when no proposal, 409 `already_decided` when a decision exists
/// (the store's own check, so two racing decisions never both win).
fn record_decision(
    svc: &StateService,
    id: &str,
    decision: &str,
    write: fn(&StateService, &str, &str) -> Result<DecisionRec, BeginError>,
) -> Result<Proposal, Problem> {
    let Some(mut p) = get_one(svc, id)? else {
        return Err(not_found());
    };
    if p.decision.is_some() {
        return Err(already_decided(p.decision.as_ref()));
    }
    match write(svc, id, decision) {
        Ok(rec) => p.decision = Some(rec),
        Err(BeginError::Store(ServiceError::AlreadyDecided)) => {
            let now = get_one(svc, id)?.and_then(|p| p.decision);
            return Err(already_decided(now.as_ref()));
        }
        Err(e) => {
            eprintln!("111 proposals: cannot record decision for {id}: {e}");
            let title = "The decision could not be saved.";
            return Err(match e {
                BeginError::Store(e) => store_problem(&e, title),
                BeginError::Kept(why) => {
                    Problem::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", title).detail(why)
                }
            });
        }
    }
    Ok(p)
}

/// [`complete`] for `p`, whose decision is pending: `p` as the store now holds it. A record that
/// cannot be completed keeps saying `pending`, and a retry is still `already_decided`.
fn complete_decision(svc: &StateService, mut p: Proposal, applied: Value) -> Proposal {
    match complete(svc, &p.id, &applied) {
        Ok(()) => {
            if let Some(d) = &mut p.decision {
                d.applied = Some(applied);
            }
        }
        Err(e) => eprintln!(
            "111 proposals: the decision on {} stands; its record still reads pending: {e}",
            p.id
        ),
    }
    p
}

/// Record `decision` for `id` (`accepted` | `dismissed`) with nothing to apply.
pub fn decide(svc: &StateService, id: &str, decision: &str) -> Result<Proposal, Problem> {
    record_decision(svc, id, decision, begin_and_complete)
}

fn not_found() -> Problem {
    Problem::new(StatusCode::NOT_FOUND, "not_found", "No such proposal.")
}

fn bad_request(detail: &str) -> Problem {
    Problem::new(
        StatusCode::BAD_REQUEST,
        "bad_request",
        "The request was refused.",
    )
    .detail(detail)
}

fn internal(e: impl std::fmt::Display) -> Problem {
    Problem::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "The proposals could not be read.",
    )
    .detail(e.to_string())
}

/// `status` from a raw query string (`None` = absent).
fn status_param(q: Option<&str>) -> Result<StatusFilter, Problem> {
    let mut status = StatusFilter::Open;
    for pair in q.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == "status" {
            status = StatusFilter::parse(v)
                .ok_or_else(|| bad_request("status must be open, decided or all."))?;
        }
    }
    Ok(status)
}

async fn list_handler(State(api): State<Arc<ApiState>>, RawQuery(q): RawQuery) -> Response {
    let filter = match status_param(q.as_deref()) {
        Ok(f) => f,
        Err(p) => return p.into_response(),
    };
    let read = match service(&api) {
        Ok(svc) => {
            let root = api.layout.root.clone();
            let read = tokio::task::spawn_blocking(move || {
                spool::sweep_with(&svc, &root);
                list(&svc, filter)
            });
            read.await.unwrap_or_else(|e| Err(internal(e)))
        }
        Err(p) => Err(p),
    };
    let proposals = match read {
        Err(p) if is_unavailable(&p) => Vec::new(),
        Err(p) => return p.into_response(),
        Ok(proposals) => proposals,
    };
    Json(json!({"schema": 1, "proposals": proposals})).into_response()
}

async fn get_handler(
    State(api): State<Arc<ApiState>>,
    id: Result<Path<String>, PathRejection>,
) -> Response {
    let Ok(Path(id)) = id else {
        return not_found().into_response();
    };
    if !valid_id(&id) {
        return not_found().into_response();
    }
    let read = match service(&api) {
        Ok(svc) => {
            let root = api.layout.root.clone();
            on_store(&svc, move |s| get_swept(s, &root, &id))
                .await
                .and_then(|r| r)
        }
        Err(p) => Err(p),
    };
    match read {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => not_found().into_response(),
        Err(p) if is_unavailable(&p) => {
            let why = p.detail.unwrap_or(p.title);
            not_found().detail(why).into_response()
        }
        Err(p) => p.into_response(),
    }
}

/// One async lock for every decision on an applied proposal (`message` and the Layer 6
/// kinds; module doc).
static MESSAGE_DECIDE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `f` over the store, off the runtime's workers.
async fn on_store<T: Send + 'static>(
    svc: &StateService,
    f: impl FnOnce(&StateService) -> T + Send + 'static,
) -> Result<T, Problem> {
    let svc = svc.clone();
    tokio::task::spawn_blocking(move || f(&svc))
        .await
        .map_err(internal)
}

/// Read again under [`MESSAGE_DECIDE`] (another request may have decided it): `Ok(Ok(p))` is the
/// open proposal whose acceptance is to be applied; `Ok(Err(p))` the answer of a decision that
/// applies nothing (a dismissal), recorded here.
async fn to_apply(
    svc: &StateService,
    p: Proposal,
    decision: &str,
) -> Result<Result<Proposal, Proposal>, Problem> {
    let id = p.id;
    if decision != "accepted" {
        let d = decision.to_string();
        return on_store(svc, move |s| decide(s, &id, &d)).await?.map(Err);
    }
    let p = on_store(svc, move |s| get_one(s, &id))
        .await??
        .ok_or_else(not_found)?;
    match &p.decision {
        Some(d) => Err(already_decided(Some(d))),
        None => Ok(Ok(p)),
    }
}

/// Write the pending record (from here a retry is `already_decided`).
async fn record_pending(svc: &StateService, id: &str) -> Result<Proposal, Problem> {
    let id = id.to_string();
    on_store(svc, move |s| record_decision(s, &id, "accepted", begin)).await?
}

/// A refusal before anything ran: the proposal reopens.
async fn reopened(svc: &StateService, id: &str, why: &str) {
    let (id, why) = (id.to_string(), why.to_string());
    if let Err(p) = on_store(svc, move |s| reopen(s, &id, &why)).await {
        eprintln!(
            "111 proposals: a refused proposal was not reopened: {:?}",
            p.detail
        );
    }
}

/// Replace the pending record with the outcome: the proposal as it now reads.
async fn finalise(svc: &StateService, accepted: Proposal, applied: Value) -> Proposal {
    let p = accepted.clone();
    on_store(svc, move |s| complete_decision(s, p, applied))
        .await
        .unwrap_or(accepted)
}

/// A decision on a `kind: message` proposal (module doc).
async fn decide_message(
    api: &ApiState,
    svc: &StateService,
    p: Proposal,
    decision: &str,
) -> Result<Proposal, Problem> {
    let _one = MESSAGE_DECIDE.lock().await;
    let p = match to_apply(svc, p, decision).await? {
        Ok(p) => p,
        Err(done) => return Ok(done),
    };
    use crate::daemon::fabric::proposal;
    // checks 1–3 first: nothing is written for a proposal that cannot go
    let handle = super::messages::handle(api)?;
    let (to, text) = proposal::prepare(&handle, p.node_id.as_deref(), &p.body).await?;
    // the pending record: from here a retry is `already_decided`
    let accepted = record_pending(svc, &p.id).await?;
    let n = match proposal::send(&handle, to, &text).await {
        Ok(n) => n,
        Err(problem) => {
            // refused: nothing was sent, so the proposal reopens
            reopened(svc, &p.id, problem.code).await;
            return Err(problem);
        }
    };
    let message_id = crate::daemon::fabric::json::msg_id(n);
    Ok(finalise(svc, accepted, json!({ "message_id": message_id })).await)
}

#[derive(Deserialize)]
struct DecisionReq {
    decision: Value,
    /// Layer 6: the hash of the consent text the user was shown (absent on the first
    /// call).
    #[serde(default)]
    accept_warning: Option<Value>,
}

async fn decision_handler(
    State(api): State<Arc<ApiState>>,
    id: Result<Path<String>, PathRejection>,
    headers: axum::http::HeaderMap,
    ext: axum::http::Extensions,
    body: Bytes,
) -> Response {
    let Ok(Path(id)) = id else {
        return not_found().into_response();
    };
    if !valid_id(&id) {
        return not_found().into_response();
    }
    let (decision, accept) = match serde_json::from_slice::<DecisionReq>(&body) {
        Ok(DecisionReq {
            decision: Value::String(d),
            accept_warning,
        }) if is_decision(&d) => match accept_warning {
            None | Some(Value::Null) => (d, None),
            Some(Value::String(h)) if super::bridge::check_hash(Some(&h)).is_ok() => (d, Some(h)),
            Some(_) => {
                return bad_request(
                    "accept_warning must be the 64-hex SHA-256 the consent carried.",
                )
                .into_response()
            }
        },
        _ => {
            return bad_request("Body must be {\"decision\": \"accepted\" | \"dismissed\"}.")
                .into_response()
        }
    };
    let svc = match service(&api) {
        Ok(s) => s,
        Err(p) => return p.into_response(),
    };
    // the store stays open until the decision is recorded (§2.2 rule 7)
    let _hold = svc.store().hold();
    let root = api.layout.root.clone();
    let p = match on_store(&svc, move |s| get_swept(s, &root, &id)).await {
        Ok(Ok(Some(p))) => p,
        Ok(Ok(None)) => return not_found().into_response(),
        Ok(Err(problem)) | Err(problem) => return problem.into_response(),
    };
    // An applied proposal is applied on acceptance (module doc). The agent's bearer
    // never reaches this handler on a POST (the global write gate, §13).
    let done: Result<Proposal, ProblemWith> = match p.kind.as_str() {
        MESSAGE_KIND => decide_message(&api, &svc, p, &decision)
            .await
            .map_err(ProblemWith::new),
        RELAY_KIND => decide_relay(&api, &svc, p, &decision, accept).await,
        BRIDGE_MESSAGE_KIND | BRIDGE_EDGE_KIND | DEVICE_KIND => {
            let by = super::auth::session_label(&api, &headers, &ext);
            decide_layer6(&api, &svc, p, &decision, accept, by).await
        }
        // Fail closed until the storage dispatch (D15) lands: accepting never records a
        // decision that applied nothing.
        kind => match storage_not_applied(kind, &decision) {
            Some(problem) => Err(problem),
            None => on_store(&svc, move |s| decide(s, &p.id, &decision))
                .await
                .and_then(|r| r)
                .map_err(ProblemWith::new),
        },
    };
    match done {
        Ok(p) => {
            api.events.publish("proposal", &p.event());
            Json(p).into_response()
        }
        Err(problem) => problem.into_response(),
    }
}

// ---------------------------------------------------------------- Layer 6 kinds

/// `409 unsupported_action` (the proposal stays open).
fn unsupported(action: &str, why: &str) -> ProblemWith {
    ProblemWith::new(
        Problem::new(
            StatusCode::CONFLICT,
            "unsupported_action",
            "This node does not apply that action.",
        )
        .detail(format!("{action:?}: {why}")),
    )
}

/// `8-storage/README.md` §16.4: a `storage` proposal runs the routes' own checks when accepted.
/// Until that dispatch exists, accepting one is `409 unsupported_action` and the proposal stays
/// open (dismissing it is the plain decision).
fn storage_not_applied(kind: &str, decision: &str) -> Option<ProblemWith> {
    (kind == STORAGE_KIND && decision == "accepted").then(|| {
        unsupported(
            STORAGE_KIND,
            "this node does not apply storage proposals yet",
        )
    })
}

fn upstream(r: &crate::daemon::fabric::proposal::Refusal) -> ProblemWith {
    ProblemWith::new(r.problem())
}

/// The stamp rule of the applied kinds (a proposal written for another node — a copied
/// agent dir — is never applied here).
fn check_own_stamp(api: &ApiState, p: &Proposal) -> Result<(), ProblemWith> {
    let own = api
        .dash
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .node_id
        .clone();
    match (own, p.node_id.as_deref()) {
        (Some(own), Some(stamp)) if own == stamp => Ok(()),
        _ => Err(upstream(&crate::daemon::fabric::proposal::Refusal::Stamp)),
    }
}

/// A decision on a Layer 6 kind (module doc).
async fn decide_layer6(
    api: &ApiState,
    svc: &StateService,
    p: Proposal,
    decision: &str,
    accept: Option<String>,
    by: String,
) -> Result<Proposal, ProblemWith> {
    let _one = MESSAGE_DECIDE.lock().await;
    let p = match to_apply(svc, p, decision).await.map_err(ProblemWith::new)? {
        Ok(p) => p,
        Err(done) => return Ok(done),
    };
    check_own_stamp(api, &p)?;
    match p.kind.as_str() {
        BRIDGE_MESSAGE_KIND => accept_bridge_message(api, svc, &p, accept, &by).await,
        BRIDGE_EDGE_KIND => accept_bridge_edge(api, svc, &p, accept, &by).await,
        _ => accept_device(api, svc, &p).await,
    }
}

/// The 409 of a preview whose targets are refused (`targets` report; `consent` = the
/// first gate that can be confirmed).
fn refused_preview(preview: &Value) -> Option<ProblemWith> {
    let mut targets = Vec::new();
    let mut first_consent: Option<Value> = None;
    let mut all_oversize = true;
    for item in preview["items"].as_array().into_iter().flatten() {
        let r = &item["plan"]["refusal"];
        if r.is_null() {
            continue;
        }
        let code = if r["code"] == "oversize" {
            "oversize"
        } else {
            all_oversize = false;
            "consent_required"
        };
        if first_consent.is_none() && !r["consent"].is_null() {
            first_consent = Some(r["consent"].clone());
        }
        targets.push(json!({
            "target": item["target"],
            "code": code,
            "detail": r["detail"],
            "consent": r["consent"],
        }));
    }
    if targets.is_empty() {
        return None;
    }
    let (code, title, detail) = match (&first_consent, all_oversize) {
        (Some(_), _) => (
            "consent_required",
            "Read and confirm the warning first.",
            "Show the text, then repeat the decision with accept_warning = its hash; nothing was queued.",
        ),
        (None, true) => (
            "oversize",
            "The text is longer than a target carries.",
            "See targets; nothing was queued. Dismiss the proposal or ask for a shorter text.",
        ),
        (None, false) => (
            "consent_required",
            "Sending is switched off for a target.",
            "See targets: turn sending on in Settings, then accept again; nothing was queued.",
        ),
    };
    let mut pw = ProblemWith::new(Problem::new(StatusCode::CONFLICT, code, title).detail(detail))
        .with("targets", Value::Array(targets));
    if let Some(c) = first_consent {
        pw = pw.with("consent", c);
    }
    Some(pw)
}

/// Record the confirmation `c` (a gate of a `bridge_message`) as this session's.
async fn confirm_gate(
    bridge: &crate::daemon::bridge::Bridge,
    c: &Value,
    by: &str,
) -> Result<(), ProblemWith> {
    let hash = c["hash"].as_str().unwrap_or_default();
    let subject = c["subject"].as_str().unwrap_or_default();
    let done = match c["action"].as_str() {
        Some("ham_confirm") => bridge.confirm_ham(subject, true, Some(hash), by).await,
        Some("uplink_send") => {
            let Some(conv) = crate::daemon::fabric::json::parse_fc_id(subject) else {
                return Err(ProblemWith::new(not_found()));
            };
            bridge.set_uplink_send(conv, true, Some(hash), by).await
        }
        _ => return Err(ProblemWith::new(internal("an unknown consent gate"))),
    };
    done.map_err(|e| e.problem())
}

async fn accept_bridge_message(
    api: &ApiState,
    svc: &StateService,
    p: &Proposal,
    accept: Option<String>,
    by: &str,
) -> Result<Proposal, ProblemWith> {
    use crate::daemon::bridge::fanout::{
        ContactTarget, FanoutRequest, FanoutTarget, ForeignTarget,
    };
    use crate::daemon::fabric::proposal::{parse_bridge_message, BridgeTarget};
    let (targets, text) = parse_bridge_message(&p.body).map_err(|r| upstream(&r))?;
    let bridge = super::bridge::bridge_of(api).map_err(ProblemWith::new)?;
    let handle = super::messages::handle(api).map_err(ProblemWith::new)?;
    let fab = handle
        .fabric()
        .cloned()
        .ok_or_else(|| ProblemWith::new(crate::daemon::fabric::not_running()))?;
    let mut list = Vec::with_capacity(targets.len());
    for t in targets {
        list.push(match t {
            BridgeTarget::Conv(id) => {
                let c = fab.foreign_conversation(id).await.map_err(|e| match e {
                    mesh111::fabric::FabricError::NotFound => ProblemWith::new(
                        Problem::new(StatusCode::NOT_FOUND, "not_found", "No such conversation.")
                            .detail(format!(
                                "{} names no conversation of this node.",
                                crate::daemon::fabric::json::fc_id(id)
                            )),
                    ),
                    other => ProblemWith::new(crate::daemon::fabric::problem(&other)),
                })?;
                FanoutTarget::Foreign(ForeignTarget {
                    network: c.network,
                    conv: crate::daemon::fabric::json::fc_id(id),
                    size_mode: None,
                })
            }
            BridgeTarget::Contact(n) => FanoutTarget::Contact(ContactTarget {
                node_id: crate::daemon::fabric::json::hex(&n),
            }),
        });
    }
    let req = FanoutRequest {
        text: text.to_string(),
        targets: list,
        size_mode: None,
    };
    // the fan-out validation, nothing written; one confirmable gate per round
    let mut accept = accept;
    loop {
        let preview = bridge.fanout_preview(&req).await.map_err(|e| e.problem())?;
        let Some(refused) = refused_preview(&preview) else {
            break;
        };
        let gate = accept.take().and_then(|h| {
            preview["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| &i["plan"]["refusal"]["consent"])
                .find(|c| c["hash"].as_str() == Some(h.as_str()))
                .cloned()
        });
        match gate {
            Some(c) => confirm_gate(&bridge, &c, by).await?,
            None => return Err(refused),
        }
    }
    let accepted = record_pending(svc, &p.id).await.map_err(ProblemWith::new)?;
    let sent = match bridge.fanout(&req).await {
        Ok(v) => v,
        Err(e) => {
            reopened(svc, &p.id, "the send was refused").await;
            return Err(e.problem());
        }
    };
    let items: Vec<Value> = sent["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| json!({ "target": i["target"], "id": i["id"] }))
        .collect();
    let applied = json!({ "group_id": sent["group_id"], "items": items });
    Ok(finalise(svc, accepted, applied).await)
}

async fn accept_bridge_edge(
    api: &ApiState,
    svc: &StateService,
    p: &Proposal,
    accept: Option<String>,
    by: &str,
) -> Result<Proposal, ProblemWith> {
    use crate::daemon::bridge::edges::EdgeOpts;
    use crate::daemon::bridge::BridgeError;
    let (src, dst, _why) =
        crate::daemon::fabric::proposal::parse_bridge_edge(&p.body).map_err(|r| upstream(&r))?;
    let bridge = super::bridge::bridge_of(api).map_err(ProblemWith::new)?;
    // the warning as it reads now (nothing is created without its hash)
    let consent: ConsentRequired = match bridge
        .create_edge(src, dst, EdgeOpts::default(), None, by)
        .await
    {
        Err(BridgeError::Consent(c)) => c,
        Err(e) => return Err(e.problem()),
        Ok(v) => {
            // cannot happen (no hash matches `None`); record it as applied
            let accepted = record_pending(svc, &p.id).await.map_err(ProblemWith::new)?;
            return Ok(finalise(svc, accepted, json!({ "edge_id": v["id"] })).await);
        }
    };
    if accept.as_deref() != Some(consent.hash.as_str()) {
        return Err(BridgeError::Consent(consent).problem());
    }
    let accepted = record_pending(svc, &p.id).await.map_err(ProblemWith::new)?;
    match bridge
        .create_edge(src, dst, EdgeOpts::default(), Some(&consent.hash), by)
        .await
    {
        Ok(v) => Ok(finalise(svc, accepted, json!({ "edge_id": v["id"] })).await),
        Err(e) => {
            reopened(svc, &p.id, "the edge was refused").await;
            Err(e.problem())
        }
    }
}

// ---------------------------------------------------------------- Layer 7: relay

/// A decision on a `relay` proposal (module doc; Layer 7 §13.2). Under the same lock and record
/// discipline as the Layer 6 kinds: every check first, then the pending record, then the change.
async fn decide_relay(
    api: &ApiState,
    svc: &StateService,
    p: Proposal,
    decision: &str,
    accept: Option<String>,
) -> Result<Proposal, ProblemWith> {
    let _one = MESSAGE_DECIDE.lock().await;
    let p = match to_apply(svc, p, decision).await.map_err(ProblemWith::new)? {
        Ok(p) => p,
        Err(done) => return Ok(done),
    };
    check_own_stamp(api, &p)?;
    let actions = super::relay7::parse_relay_body(&p.body)?;
    let prepared = super::relay7::prepare_relay(api, actions, accept).await?;
    let accepted = record_pending(svc, &p.id).await.map_err(ProblemWith::new)?;
    match super::relay7::apply_relay(api, prepared).await {
        Ok(applied) => Ok(finalise(svc, accepted, applied).await),
        Err(e) => {
            reopened(svc, &p.id, "the relay change was refused").await;
            Err(e)
        }
    }
}

/// A `device` proposal: the device core's applier decides and records it (module doc).
async fn accept_device(
    api: &ApiState,
    svc: &StateService,
    p: &Proposal,
) -> Result<Proposal, ProblemWith> {
    use crate::daemon::devices::applier::{self, Applier, ApplierRequest};
    let Some(ap) = api.ext::<Arc<Applier>>() else {
        return Err(unsupported(
            "device",
            "the device core's apply, probe and revert loop is not wired on this node",
        ));
    };
    let req = ApplierRequest::from_body(&p.id, &p.body).map_err(|e| e.problem())?;
    // V5-1: the loop runs to its end in a task of its own (a tab that navigates away
    // drops this future, never the probe, the revert or the decision record)
    applier::apply_detached(ap, req)
        .await
        .map_err(|e| e.problem())?;
    let id = p.id.clone();
    on_store(svc, move |s| get_one(s, &id))
        .await
        .and_then(|r| r)
        .map_err(ProblemWith::new)?
        .ok_or_else(|| ProblemWith::new(not_found()))
}

pub fn router() -> ApiRouter {
    axum::Router::new()
        .route("/api/v1/proposals", get(list_handler))
        .route("/api/v1/proposals/{id}", get(get_handler))
        .route("/api/v1/proposals/{id}/decision", post(decision_handler))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A node root and the service over its store, a fixed key for the identity's.
    fn node() -> (tempfile::TempDir, StateService) {
        let dir = tempfile::tempdir().unwrap();
        let key = mesh111::keys::ModeS::new(zeroize::Zeroizing::new([7; 32]), [9; 32]);
        let store = crate::daemon::state::NodeState::new(dir.path(), &key);
        (dir, StateService::of(Arc::new(store)))
    }

    /// `body` as the agent leaves it in its spool, at `<root>/agent/proposals/<name>`.
    fn spooled(root: &FsPath, name: &str, body: &str) {
        let dir = root.join(spool::PROPOSALS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), body).unwrap();
    }

    fn write_prop(root: &FsPath, id: &str, created_at: &str) {
        let body = json!({
            "schema": 1, "id": id, "node_id": null, "task_id": null,
            "kind": "chat", "title": format!("t-{id}"), "body": "b", "created_at": created_at
        });
        spooled(root, &format!("{id}.json"), &body.to_string());
    }

    fn ids(svc: &StateService, filter: StatusFilter) -> Vec<String> {
        list(svc, filter)
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect()
    }

    #[test]
    fn an_accepted_storage_proposal_is_refused_and_a_dismissed_one_is_not() {
        assert!(storage_not_applied("storage", "accepted").is_some());
        assert!(storage_not_applied("storage", "dismissed").is_none());
        assert!(storage_not_applied("chat", "accepted").is_none());
    }

    #[test]
    fn id_rule() {
        assert!(valid_id("prop-18f2a-0001"));
        assert!(valid_id("a_B-9"));
        assert!(valid_id(&"x".repeat(128)));
        for bad in ["", "../x", "a.b", "a/b", "a b", "é", &"x".repeat(129)] {
            assert!(!valid_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn list_sorts_filters_and_skips_junk() {
        let (dir, svc) = node();
        let root = dir.path();
        assert!(ids(&svc, StatusFilter::All).is_empty(), "nothing yet");
        write_prop(root, "prop-a", "2026-10-01T10:00:00Z");
        write_prop(root, "prop-b", "2026-10-02T10:00:00.5Z");
        write_prop(root, "prop-c", "not a date");
        spooled(root, "broken.json", "{nope");
        spooled(root, ".prop-z.json.tmp-1-0", "{}");
        spooled(root, "notes.txt", "x");
        // id inside does not match the file name → skipped
        let y = json!({"id": "prop-y", "kind": "chat", "title": "t", "body": "b", "created_at": "2026-10-03T00:00:00Z"});
        spooled(root, "prop-x.json", &y.to_string());
        assert!(
            ids(&svc, StatusFilter::All).is_empty(),
            "no route swept yet"
        );
        spool::sweep_with(&svc, root);
        assert_eq!(ids(&svc, StatusFilter::All), ["prop-b", "prop-a", "prop-c"]);

        let done = decide(&svc, "prop-a", "dismissed").unwrap();
        assert_eq!(done.decision.as_ref().unwrap().applied, None);
        assert_eq!(ids(&svc, StatusFilter::Open), ["prop-b", "prop-c"]);
        let decided = list(&svc, StatusFilter::Decided).unwrap();
        assert_eq!(decided.len(), 1);
        assert_eq!(decided[0].decision, done.decision);
        assert_eq!(ids(&svc, StatusFilter::All), ["prop-b", "prop-a", "prop-c"]);

        // second decision conflicts; unknown proposal is 404
        for (id, code) in [
            ("prop-a", "already_decided"),
            ("prop-nope", "not_found"),
            ("../prop-a", "not_found"),
        ] {
            assert_eq!(decide(&svc, id, "accepted").unwrap_err().code, code, "{id}");
        }
        assert_eq!(
            std::fs::read_dir(root.join("agent")).unwrap().count(),
            1,
            "the spool only: no decision file"
        );
    }

    /// A list writes nothing: neither a record nor a `seq` (row D7).
    #[test]
    fn a_list_writes_nothing() {
        let (dir, svc) = node();
        write_prop(dir.path(), "prop-a", "2026-10-01T10:00:00Z");
        spool::sweep_with(&svc, dir.path());
        let next = || {
            svc.store().read(|c| {
                let sql = "SELECT value FROM meta WHERE key = 'next_seq'";
                c.query_row(sql, [], |r| r.get::<_, i64>(0))
                    .map_err(StateError::from)
            })
        };
        let before = next().unwrap();
        for f in [StatusFilter::Open, StatusFilter::Decided, StatusFilter::All] {
            list(&svc, f).unwrap();
        }
        get_swept(&svc, dir.path(), "prop-a").unwrap().unwrap();
        assert_eq!(next().unwrap(), before);
    }

    /// The crash window between the pending record and the proposal's own state: the record decides
    /// how it reads, in every list.
    #[test]
    fn a_proposal_reads_decided_by_its_record_alone() {
        let (dir, svc) = node();
        write_prop(dir.path(), "prop-a", "2026-10-01T10:00:00Z");
        write_prop(dir.path(), "prop-b", "2026-10-02T10:00:00Z");
        spool::sweep_with(&svc, dir.path());
        let pending = json!({"schema": 1, "decision": "accepted", "at": "2026-10-03T00:00:00Z"});
        svc.decision_begin("prop-a", &pending).unwrap();
        assert_eq!(ids(&svc, StatusFilter::Open), ["prop-b"]);
        assert_eq!(ids(&svc, StatusFilter::Decided), ["prop-a"]);
        assert_eq!(ids(&svc, StatusFilter::All), ["prop-b", "prop-a"]);
        let a = get_one(&svc, "prop-a").unwrap().unwrap().decision.unwrap();
        assert_eq!(a.applied, Some(json!({"pending": true})));
        assert_eq!(
            decide(&svc, "prop-a", "accepted").unwrap_err().code,
            "already_decided"
        );
    }

    /// A decision with nothing to apply is recorded whole or not at all: whichever of its writes the
    /// store refuses, nothing is left pending and the proposal is open, to decide again.
    #[test]
    fn a_decision_that_applies_nothing_is_never_left_pending() {
        let (dir, svc) = node();
        let sql = |sql: &str| {
            let run = |w: &crate::daemon::state::Writer<'_>| {
                w.tx().execute_batch(sql).map_err(StateError::from)
            };
            svc.store().write(Durability::Normal, run).unwrap();
        };
        for (id, decision) in [("prop-a", "dismissed"), ("prop-b", "accepted")] {
            write_prop(dir.path(), id, "2026-10-01T10:00:00Z");
            spool::sweep_with(&svc, dir.path());
            // the write that ends it: a disk that filled since the first
            sql("CREATE TRIGGER refused BEFORE INSERT ON records \
                 WHEN NEW.ns = 'agent/decisions' AND NEW.state = 'decided' \
                 BEGIN SELECT RAISE(ABORT, 'full'); END");
            let e = decide(&svc, id, decision).unwrap_err();
            assert_eq!((e.status, e.code), (500, "internal"), "{e:?}");
            assert!(svc.get(DECISIONS_NS, id).unwrap().is_none());
            assert_eq!(get_one(&svc, id).unwrap().unwrap().decision, None);
            assert_eq!(ids(&svc, StatusFilter::Open), [id]);

            sql("DROP TRIGGER refused");
            let done = decide(&svc, id, decision).unwrap().decision.unwrap();
            assert_eq!((done.decision.as_str(), &done.applied), (decision, &None));
            assert_eq!(get_one(&svc, id).unwrap().unwrap().decision, Some(done));
            for ns in [DECISIONS_NS, PROPOSALS_NS] {
                assert_eq!(svc.get(ns, id).unwrap().unwrap().state, DECIDED);
            }
        }
    }

    /// Row D8: such a decision whose older file could not be written everywhere a revert looks is
    /// not recorded, and leaves no file of it: that one would hold the proposal decided.
    #[test]
    fn a_decision_not_recorded_leaves_no_older_file() {
        let (dir, svc) = node();
        let root = dir.path();
        write_prop(root, "prop-a", "2026-10-01T10:00:00Z");
        spool::sweep_with(&svc, root);
        // one v0 file the import left, one it kept, whose decisions directory is no directory
        write_prop(root, "prop-a", "2026-10-01T10:00:00Z");
        let kept = root.join(legacy::LEGACY_DIR);
        std::fs::create_dir_all(kept.join("proposals")).unwrap();
        let left = root.join("agent/proposals/prop-a.json");
        std::fs::copy(left, kept.join("proposals/prop-a.json")).unwrap();
        std::fs::write(kept.join("decisions"), "").unwrap();
        assert_eq!(
            decide(&svc, "prop-a", "dismissed").unwrap_err().code,
            "internal"
        );
        assert!(!legacy::decision_waits(root, "prop-a"), "its file stays");
        assert_eq!(ids(&svc, StatusFilter::Open), ["prop-a"]);
        std::fs::remove_file(kept.join("decisions")).unwrap();
        decide(&svc, "prop-a", "dismissed").unwrap();
        let held = svc.get(DECISIONS_NS, "prop-a").unwrap().unwrap().body;
        for file in [root.join("agent"), kept] {
            let file = std::fs::read(file.join("decisions/prop-a.json")).unwrap();
            assert_eq!(file.strip_suffix(b"\n"), Some(held.as_slice()));
        }
    }

    /// Row D8: a proposal the store holds undecided from a run before a revert, decided since under
    /// the older release, whose file the import has not taken: never decided a second time.
    #[test]
    fn a_decision_waiting_for_the_import_is_not_made_twice() {
        let (dir, svc) = node();
        write_prop(dir.path(), "prop-a", "2026-10-01T10:00:00Z");
        spool::sweep_with(&svc, dir.path());
        let decisions = dir.path().join("agent/decisions");
        std::fs::create_dir_all(&decisions).unwrap();
        let older = json!({"schema": 1, "decision": "accepted", "at": "2026-10-02T10:00:00Z"});
        std::fs::write(decisions.join("prop-a.json"), older.to_string()).unwrap();
        for d in ["accepted", "dismissed"] {
            let refused = decide(&svc, "prop-a", d).unwrap_err();
            assert_eq!(refused.code, "already_decided", "{refused:?}");
            assert!(refused.detail.unwrap().contains("earlier release"));
        }
        assert!(svc.get(DECISIONS_NS, "prop-a").unwrap().is_none());
        assert!(legacy::import(dir.path(), svc.store()).kept.is_empty());
        let now = get_one(&svc, "prop-a").unwrap().unwrap().decision.unwrap();
        assert_eq!((now.decision.as_str(), now.applied), ("accepted", None));
    }

    /// Fail closed: a decision record that does not read never shows its proposal as open.
    #[test]
    fn a_damaged_decision_record_never_reads_open() {
        let (dir, svc) = node();
        write_prop(dir.path(), "prop-a", "2026-10-01T10:00:00Z");
        spool::sweep_with(&svc, dir.path());
        for body in [
            json!({"schema": 1}),
            json!({"decision": "maybe", "at": "x"}),
        ] {
            svc.decision_begin("prop-a", &body).unwrap();
            for f in [StatusFilter::Open, StatusFilter::Decided, StatusFilter::All] {
                assert!(ids(&svc, f).is_empty(), "{body}");
            }
            assert!(get_one(&svc, "prop-a").unwrap().is_none(), "{body}");
            let refused = decide(&svc, "prop-a", "accepted").unwrap_err();
            assert_eq!(refused.code, "not_found", "{body}");
            assert!(svc.decision_reopen("prop-a").unwrap());
        }
    }

    /// The `event: proposal` frame keeps its shape: the stored `applied` is the GET's alone.
    #[test]
    fn a_frame_carries_no_applied() {
        let (dir, svc) = node();
        write_prop(dir.path(), "prop-a", "2026-10-01T10:00:00Z");
        spool::sweep_with(&svc, dir.path());
        assert_eq!(summary(&svc, "prop-a").unwrap()["decision"], Value::Null);
        let rec = begin(&svc, "prop-a", "accepted").unwrap();
        let frame = summary(&svc, "prop-a").unwrap();
        let shape = json!({"decision": "accepted", "at": rec.at});
        assert_eq!(frame["decision"], shape);
    }

    /// The enum on the `Proposal.kind` line of the contract, read from the checkout (skipped without it).
    fn contract_kinds() -> Option<Vec<String>> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../4-interface/api/openapi.yaml");
        let text = std::fs::read_to_string(path).ok()?;
        let line = text.lines().find(|l| {
            l.trim_start()
                .starts_with("kind: { type: string, enum: [diagnose, propose, patch, chat,")
        })?;
        let list = line.split("enum: [").nth(1)?.split(']').next()?;
        Some(list.split(',').map(|k| k.trim().to_string()).collect())
    }

    #[test]
    fn kinds_mirror_the_contract_enum_with_relay_last() {
        assert_eq!(KINDS.len(), 10);
        assert_eq!(KINDS[8], "relay");
        assert_eq!(KINDS[9], "storage");
        if let Some(contract) = contract_kinds() {
            assert_eq!(
                contract[..KINDS.len()],
                KINDS,
                "openapi.yaml Proposal.kind and KINDS differ"
            );
            // Layer 9's four are in the contract ahead of their row (L9 C3 before D25)
            assert_eq!(contract[10..], ["repair", "fix", "human_step", "kb_draft"]);
        }
    }

    #[test]
    fn unknown_kind_is_an_upstream_error() {
        let (dir, svc) = node();
        let root = dir.path();
        let file = |id: &str, kind: &str| {
            let body = json!({"id": id, "kind": kind, "title": "t", "body": "b",
                "created_at": "2026-10-01T10:00:00Z"});
            spooled(root, &format!("{id}.json"), &body.to_string());
        };
        for kind in KINDS {
            let id = format!("prop-{kind}");
            file(&id, kind);
            let p = get_swept(&svc, root, &id).unwrap().unwrap();
            assert_eq!(p.kind, kind);
        }
        file("prop-evil", "rm -rf /");
        // the routes' read, a decision's included, refuses it by name; nothing is written
        let p = get_swept(&svc, root, "prop-evil").unwrap_err();
        assert_eq!((p.status, p.code), (502, "upstream_error"));
        assert!(
            p.detail.as_deref().unwrap().contains("\"rm -rf /\""),
            "{p:?}"
        );
        assert_eq!(
            decide(&svc, "prop-evil", "accepted").unwrap_err().code,
            "not_found"
        );
        assert!(svc.get(DECISIONS_NS, "prop-evil").unwrap().is_none());
        // lists and events skip it; the valid ones still show
        let ids = ids(&svc, StatusFilter::All);
        assert_eq!(ids.len(), KINDS.len());
        assert!(!ids.contains(&"prop-evil".to_string()));
        assert!(summary(&svc, "prop-evil").is_none());
    }

    #[test]
    fn list_caps_at_max() {
        let (_dir, svc) = node();
        for i in 0..(MAX_LIST + 5) {
            let id = format!("prop-{i:04}");
            let body = json!({"id": id, "kind": "chat", "title": "t", "body": "b",
                "created_at": "2026-10-01T10:00:00Z"});
            svc.put(PROPOSALS_NS, &id, UNDECIDED, body.to_string().as_bytes())
                .unwrap();
        }
        let all = ids(&svc, StatusFilter::All);
        assert_eq!(all.len(), MAX_LIST);
        // same timestamp → id descending
        assert_eq!(all[0], format!("prop-{:04}", MAX_LIST + 4));
        assert_eq!(ids(&svc, StatusFilter::Open), all);
    }

    #[test]
    fn status_query_parsing() {
        assert_eq!(status_param(None).unwrap(), StatusFilter::Open);
        assert_eq!(status_param(Some("status=all")).unwrap(), StatusFilter::All);
        assert_eq!(
            status_param(Some("x=1&status=decided")).unwrap(),
            StatusFilter::Decided
        );
        assert_eq!(
            status_param(Some("status=bogus")).unwrap_err().code,
            "bad_request"
        );
    }
}
