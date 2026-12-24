//! `POST /api/v1/chat` · `GET /chat/history` · `GET /agent/status` ·
//! `POST /agent/task` — relay to `111-agent` (spec §10), plus the
//! `/v1/agent/events` subscriber that republishes agent activity on
//! `/api/v1/events` as `agent` + `proposal` frames (§10.1).
//!
//! ## Upstream
//!
//! The agent is reachable iff the daemon's mirror says its child is `running`
//! (`DashboardState.intelligence.agent`, refreshed every 2 s from the
//! `IntelligenceHandle`); any other state answers `503 agent_unavailable`
//! without dialing. The base URL is, in order: [`RelayConfig::base`] (tests point
//! it at a stub), `intelligence.agent_url` (= `/api/status.intelligence.agent_url`),
//! [`AGENT_URL`]. It must be `http://<loopback>:port` ([`http_async::Target`]).
//! Configure by inserting an `Arc<RelayConfig>` with [`ApiState::insert_ext`];
//! absent = [`RelayConfig::default`] (production).
//!
//! Budgets: connect 2 s. `history`, `status`, `task`: whole exchange 10 s.
//! `chat`: stream head 10 s, then the whole stream 10 min; `stream:false` gets
//! the 10 min budget for the whole exchange (a non-streamed turn on a small CPU
//! takes minutes, so the 10 s budget cannot apply to it).
//!
//! ## Error normalization (api/README.md "Errors")
//!
//! | upstream | `/api/v1` problem |
//! |---|---|
//! | connect refused / timeout, child not running | `503 agent_unavailable` |
//! | `503 {"error":"model unavailable"}` | `503 model_unavailable` |
//! | `400` (JSON `{error}`), `415`/`422` (plain text) | `400 bad_request`, upstream text as `detail` |
//! | `409 {"error":"needs hub"}` | `409 needs_hub` |
//! | any other status, non-JSON success, broken body | `502 upstream_error` |
//! | head/body budget exceeded | `504 upstream_error` |
//!
//! ## Chat stream translation
//!
//! Upstream frames are `data:` JSON lines; each is translated as soon as its
//! line is complete (nothing is buffered beyond one partial line):
//! `delta` → `event: token {text}` · `tool_call` → `event: tool {name}` ·
//! `done` → `event: done {conversation_id, reply, tool_trace}` and end ·
//! `error` → `event: error {error, code:"upstream_error"}` and end · `[DONE]` →
//! end · comment lines → `: keep-alive`. An upstream that closes (or exceeds
//! the 10 min budget) before a terminal frame yields `event: error
//! {"error":"stream ended"|"stream timed out","code":"upstream_error"}`. Unknown
//! frame types are skipped (additive upstream evolution). A pre-stream failure
//! (any upstream response that is not `200 text/event-stream`) is answered as
//! problem+json, never SSE. The agent's `message` frames are never forwarded
//! (below).
//!
//! ## Chat through `111d` (Layer 8 `os/8-storage/README.md` §2.3; row D5)
//!
//! `111d` keeps the conversation in its node-state store (§2.2): a head record
//! in [`CONVERSATIONS_NS`] and the stream `agent/conversations/<id>` of its
//! messages, one OpenAI message object an entry.
//!
//! - **`history` in** (§2.3 rule 1): every forwarded chat body carries
//!   `history`, the newest whole messages of the stream up to [`HISTORY_MAX`]
//!   as serialized JSON, cut at a message boundary, oldest first: one read of
//!   the stream by `seq` descending that stops at the bound, so a turn costs
//!   the same whatever the conversation's length. `[]` for a new conversation,
//!   and `[]` while the store is unavailable: the key is always sent, since a
//!   body without it is an older `111d` to the agent, which then reads and
//!   appends `conversations/<id>.jsonl` (Layer 8 row A1).
//! - **The turn saved on `done`** (§2.3 rule 3): the messages the agent's
//!   `message` frames carried (a `stream: false` answer's `messages`) are
//!   appended to the stream, the head put first with a new `seq`, in one
//!   `NORMAL` transaction; no `message` frame reaches the browser and
//!   `messages` is stripped from a non-streamed answer, so the browser's
//!   frames and `done` are unchanged. A turn that ends in `error`, a dropped
//!   upstream or the deadline saves nothing.
//! - **Persist with no browser** (§2.3 rule 4; §22 C10): one relay task per
//!   turn owns the upstream from its request on and drains it to `done` or the
//!   deadline whether or not a browser reads; the browser's stream is a
//!   channel that task feeds (a browser that leaves only closes the channel),
//!   and a `stream: false` answer reaches the handler through a one-shot the
//!   task fills. The task holds the store open for the turn (a
//!   [`Hold`](crate::daemon::state::Hold), §2.2 rule 7) and marks the
//!   conversation in use (no reclaim takes it mid-turn, §4.4).
//! - **Not saved** (§2.2 rule 8; §4.5 `full`; §22 D12): with the store
//!   unavailable, or the `agent` class `full`, the turn is answered and not
//!   saved (the chat view's notice reads `GET /api/v1/storage`).
//! - **History** (§2.3 rule 5): `GET /api/v1/chat/history` is answered from
//!   the store, shape unchanged, with the agent down too (an unknown id: 200
//!   with no messages; the newest whole messages up to [`HISTORY_READ_MAX`]);
//!   `503 store_unavailable` while the store is unavailable. A read writes
//!   nothing (§2.2 rule 9).
//! - **Status** (§2.3 rule 6; §22 C15): the relayed `GET /api/v1/agent/status`
//!   carries the store's count of conversations in place of the agent's count
//!   of files; with the store closed for the run the agent's own figure passes.
//!
//! **Never adds** (§1 rule 2): a task beyond the one relay task per turn, a
//! buffer beyond one turn (the turn's messages, at most [`TURN_MAX`], and the
//! browser's backlog, at most [`BROWSER_BACKLOG_MAX`]), a write on a history
//! or a status read.
//!
//! ## Events subscriber ([`start_events`])
//!
//! While the agent child is `running`, keep `GET /v1/agent/events` open; on
//! close or failure reconnect with backoff 1 s → 30 s (reset after a session
//! that delivered data); while the child is not running, poll its state every
//! 2 s without dialing. A connection that is silent for 45 s (three missed
//! upstream keep-alives) is dropped and redialed. Every new frame is published
//! verbatim as `event: agent`. Upstream replays its last 50 frames on every
//! connect, so frames are deduped on `seq` across reconnects ([`Dedupe`]; a
//! journal reset upstream is detected and resynced). For `proposal.written` —
//! and `task.done` carrying `detail.proposal_id`, since task-made proposals are
//! journaled only as `task.done` — the proposal file is read and published as
//! `event: proposal` (`{id,title,kind,created_at,decision}`), unless the frame
//! predates this subscriber (replayed history after a daemon restart).
//!
//! The spool's hand-off (Layer 8 §2.4 rule 2, row D6; `state::spool`): the file
//! a `proposal.written` or a terminal task event (`task.done`, `task.failed`,
//! `task.orphaned`, `task.refused`) names is ingested into the node-state store
//! and unlinked, before the `proposal` frame is built and never gated on the
//! freshness test above; every (re)subscription sweeps the spool first. Only
//! the kinds whose readers read the store are taken (`spool::HANDED_OVER`).

use super::proposals;
use super::{ApiRouter, ApiState, Problem};
use crate::daemon::intelligence::{ChildDisplay, AGENT_URL};
use crate::daemon::state::service::{stream_of, Class, InUse, Ops, ServiceError, StateService};
use crate::daemon::state::spool;
use crate::daemon::state::{Durability, Hold, StateError};
use crate::util::http_async::{self, Target};
use axum::body::{Body, Bytes};
use axum::extract::{RawQuery, State};
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Weak};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

/// Relay tuning (insert an `Arc<RelayConfig>` via [`ApiState::insert_ext`]).
#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// Upstream base override (`http://127.0.0.1:port`); `None` follows
    /// `intelligence.agent_url`, then [`AGENT_URL`].
    pub base: Option<String>,
    pub connect_timeout: Duration,
    /// Whole exchange for non-streaming routes; head wait for `chat` streams.
    pub request_timeout: Duration,
    /// Whole `chat` stream (and the whole `stream:false` exchange).
    pub stream_timeout: Duration,
    /// Events subscriber reconnect backoff (doubling from min to max).
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// Events connection silent this long is redialed.
    pub events_idle: Duration,
    /// Poll interval while the agent child is not running.
    pub absent_poll: Duration,
}

impl Default for RelayConfig {
    fn default() -> Self {
        RelayConfig {
            base: None,
            connect_timeout: Duration::from_secs(2),
            request_timeout: Duration::from_secs(10),
            stream_timeout: Duration::from_secs(600),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            events_idle: Duration::from_secs(45),
            absent_poll: Duration::from_secs(2),
        }
    }
}

fn config(api: &ApiState) -> Arc<RelayConfig> {
    api.ext::<Arc<RelayConfig>>().unwrap_or_default()
}

/// Largest upstream body read whole (history of a long conversation).
const MAX_BODY: usize = 8 << 20;
/// `ChatRequest.message` bounds (characters).
const MESSAGE_MAX: usize = 16_000;
/// Longest SSE line / event accepted from upstream.
const MAX_SSE: usize = 1 << 20;
/// Upstream replays this many journal frames on connect.
const UPSTREAM_REPLAY: u64 = 50;
/// `proposal` frames are not emitted for events older than subscriber start
/// minus this slack.
const FRESH_SLACK: Duration = Duration::from_secs(5);

/// The conversations' namespace in the node-state store (§2.2 rule 5): one head
/// record per conversation, its messages the stream `agent/conversations/<id>`.
pub const CONVERSATIONS_NS: &str = "agent/conversations";
/// The state of a conversation's head (§2.2 rule 4; a state is
/// `[a-z0-9_-]{1,64}`): a conversation has no lifecycle, so one state.
pub const CONVERSATION_STATE: &str = "chat";
/// A new conversation's head body; an existing head keeps its own (the legacy
/// import's `legacy_lines`, §2.5).
const HEAD_BODY: &[u8] = br#"{"schema":1}"#;
/// The most `history` takes as serialized JSON, brackets and commas included
/// (§2.3 rule 1: the newest whole messages up to 512 KiB; default, measured at
/// build).
pub const HISTORY_MAX: usize = 512 * 1024;
/// The largest message a turn saves, as serialized JSON: one that fits a
/// `history` window alone. The agent cuts each `message` frame to 512 KiB with
/// its 29 B of framing (§2.3 rule 2), so every message it sends fits; a larger
/// one breaks that contract and is skipped. Other writers of a conversation's
/// stream are not held to it (J9 takes a body up to 1 MiB, the legacy import
/// keeps each line whole, §2.5, and an older agent's tool result may be 1 MiB,
/// `A/src/tools.rs:554`): the window passes over a stored message that fits no
/// window ([`newest_messages`]), so none can keep it from the messages before
/// it. A writer that cuts its larger messages to this bound with the agent's
/// marker keeps their heads in the window.
pub const STORED_MESSAGE_MAX: usize = HISTORY_MAX - 2;
/// The most one turn's messages take together (the agent's own bound on a
/// turn's frames, §2.3 rule 2): over it the turn is answered and not saved.
pub const TURN_MAX: usize = 4 << 20;
/// The most `GET /api/v1/chat/history` answers (§2.3 rule 5): the newest whole
/// messages up to the bound under which the relay read the agent's answer to
/// that route before (`MAX_BODY`), so a history read costs the same whatever
/// the conversation's length.
pub const HISTORY_READ_MAX: usize = MAX_BODY;
/// The most a browser that does not read is owed (§2.3 rule 4: one turn's
/// frames): over it the browser's stream is closed and the turn still drains.
pub const BROWSER_BACKLOG_MAX: usize = MAX_BODY;
/// A conversation's messages, newest first (§2.3 rule 1): a seek on
/// `entries`' (`stream`, `seq`) key, read until the window is full. A body over
/// `?2` bytes, one no window can hold, reads as NULL: its length comes from the
/// row's header (`body` is a BLOB, STRICT), its bytes are never loaded.
const NEWEST: &str = "SELECT CASE WHEN length(body) <= ?2 THEN body END \
                      FROM entries WHERE stream = ?1 ORDER BY seq DESC";
/// The conversations the store holds (§2.3 rule 6): a count over the
/// `records` key's range for the namespace.
const CONVERSATIONS: &str = "SELECT count(*) FROM records WHERE ns = ?1";
/// The roles a stored message may carry (`API` `ChatHistory.messages[].role`).
const ROLES: [&str; 4] = ["user", "assistant", "tool", "system"];

// ---------------------------------------------------------------- problems

fn agent_unavailable(detail: impl Into<String>) -> Problem {
    Problem::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "agent_unavailable",
        "The local AI agent is not reachable.",
    )
    .detail(detail)
}

fn model_unavailable(detail: impl Into<String>) -> Problem {
    Problem::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "model_unavailable",
        "The agent's language model is not running.",
    )
    .detail(detail)
}

fn bad_request(detail: impl Into<String>) -> Problem {
    Problem::new(
        StatusCode::BAD_REQUEST,
        "bad_request",
        "The request was refused.",
    )
    .detail(detail)
}

fn upstream_error(status: StatusCode, detail: impl Into<String>) -> Problem {
    Problem::new(status, "upstream_error", "The local AI agent failed.").detail(detail)
}

/// `503 store_unavailable` (§2.2 rule 8; §16.2 `Problem.code`): the node-state
/// store does not open; `detail` is its reason.
fn store_unavailable(detail: impl Into<String>) -> Problem {
    Problem::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "store_unavailable",
        "The node-state store is unavailable.",
    )
    .detail(detail)
}

/// A history read the store refused for another reason than its being closed
/// (a statement SQLite refused, a damaged value).
fn store_failed(detail: impl Into<String>) -> Problem {
    Problem::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "The node-state store could not be read.",
    )
    .detail(detail)
}

fn transport_problem(e: http_async::Error) -> Problem {
    match e {
        http_async::Error::Connect(d) => {
            agent_unavailable(format!("Cannot connect to 111-agent: {d}"))
        }
        http_async::Error::Timeout => upstream_error(
            StatusCode::GATEWAY_TIMEOUT,
            "111-agent did not answer in time.",
        ),
        http_async::Error::Protocol(d) => upstream_error(StatusCode::BAD_GATEWAY, d),
    }
}

/// Human text of an upstream error body: JSON `{error}` or the plain text.
fn upstream_text(body: &[u8]) -> String {
    let text = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_string());
    let mut text: String = text.chars().take(500).collect();
    if text.is_empty() {
        text = "(empty response)".into();
    }
    text
}

/// Map a non-success upstream response to the contract envelope.
pub fn upstream_problem(status: StatusCode, body: &[u8]) -> Problem {
    let text = upstream_text(body);
    match status.as_u16() {
        503 if text == "model unavailable" => model_unavailable(format!("111-agent: {text}")),
        503 => agent_unavailable(format!("111-agent: {text}")),
        400 | 415 | 422 => bad_request(text),
        409 => Problem::new(
            StatusCode::CONFLICT,
            "needs_hub",
            "This task needs a hub node.",
        )
        .detail(text),
        _ => upstream_error(
            StatusCode::BAD_GATEWAY,
            format!("111-agent answered {}: {text}", status.as_u16()),
        ),
    }
}

// ---------------------------------------------------------------- upstream

/// The upstream to dial, or why there is none.
fn upstream(api: &ApiState, cfg: &RelayConfig) -> Result<Target, Problem> {
    let intel = api.dash.read().unwrap().intelligence.clone();
    let why = match intel.agent {
        ChildDisplay::Running => None,
        ChildDisplay::Absent => Some("111-agent is not installed on this node."),
        ChildDisplay::Backoff => Some("111-agent is restarting after a crash."),
        ChildDisplay::Degraded => Some("111-agent keeps crashing; its restarts are backed off."),
        ChildDisplay::Stopped => Some("111-agent was stopped."),
    };
    if let Some(why) = why {
        return Err(agent_unavailable(why));
    }
    let base = cfg
        .base
        .clone()
        .or(intel.agent_url)
        .unwrap_or_else(|| AGENT_URL.to_string());
    Target::parse(&base).map_err(|e| {
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "The agent relay is misconfigured.",
        )
        .detail(e)
    })
}

fn json_response(status: StatusCode, body: Vec<u8>) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// One request/response exchange within `budget`; a 2xx JSON body is passed
/// through verbatim (same status), anything else is normalized.
async fn exchange(
    api: &ApiState,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
    budget: Duration,
) -> Result<Response, Problem> {
    let cfg = config(api);
    let target = upstream(api, &cfg)?;
    let deadline = Instant::now() + budget;
    let (status, bytes) = exchange_with(&target, &cfg, method, path, body, deadline).await?;
    Ok(json_response(status, bytes))
}

/// [`exchange`] against a resolved `target`, until `deadline`: the 2xx status
/// and its JSON body, anything else normalized.
async fn exchange_with(
    target: &Target,
    cfg: &RelayConfig,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
    deadline: Instant,
) -> Result<(StatusCode, Vec<u8>), Problem> {
    let resp = http_async::send(target, method, path, body, cfg.connect_timeout, deadline)
        .await
        .map_err(transport_problem)?;
    let status = resp.status;
    let media = resp.media_type();
    let bytes = resp
        .read_to_end(MAX_BODY, deadline)
        .await
        .map_err(transport_problem)?;
    if !status.is_success() {
        return Err(upstream_problem(status, &bytes));
    }
    let is_json = media.as_deref() == Some("application/json")
        && serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_ok();
    if !is_json {
        return Err(upstream_error(
            StatusCode::BAD_GATEWAY,
            format!("111-agent sent a non-JSON {} reply.", status.as_u16()),
        ));
    }
    Ok((status, bytes))
}

fn respond(r: Result<Response, Problem>) -> Response {
    r.unwrap_or_else(IntoResponse::into_response)
}

// ---------------------------------------------------------------- validation

fn body_object(body: &[u8]) -> Result<serde_json::Map<String, Value>, Problem> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(bad_request("The body must be a JSON object.")),
        Err(e) => Err(bad_request(format!("The body is not valid JSON: {e}"))),
    }
}

/// A validated `ChatRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatRequest {
    pub conversation_id: String,
    pub message: String,
    pub stream: bool,
}

/// Validate against the contract `ChatRequest` (conversation id pattern,
/// message 1..=16000 characters and not blank, optional boolean `stream`).
pub fn parse_chat(body: &[u8]) -> Result<ChatRequest, Problem> {
    let m = body_object(body)?;
    let conversation_id = match m.get("conversation_id") {
        Some(Value::String(s)) if proposals::valid_id(s) => s.clone(),
        None | Some(Value::Null) => return Err(bad_request("conversation_id is required.")),
        Some(_) => {
            return Err(bad_request(
                "conversation_id must match ^[A-Za-z0-9_-]{1,128}$.",
            ))
        }
    };
    let message = match m.get("message") {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => return Err(bad_request("message is required.")),
        Some(_) => return Err(bad_request("message must be a string.")),
    };
    let chars = message.chars().count();
    if chars == 0 || chars > MESSAGE_MAX {
        return Err(bad_request(format!(
            "message must be 1 to {MESSAGE_MAX} characters (got {chars})."
        )));
    }
    if message.trim().is_empty() {
        return Err(bad_request("message must not be blank."));
    }
    let stream = match m.get("stream") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad_request("stream must be a boolean.")),
    };
    Ok(ChatRequest {
        conversation_id,
        message,
        stream,
    })
}

#[derive(Debug, Serialize)]
struct TaskRequest {
    kind: String,
    refs: Vec<String>,
    note: Option<String>,
}

fn parse_task(body: &[u8]) -> Result<TaskRequest, Problem> {
    let m = body_object(body)?;
    let kind = match m.get("kind") {
        Some(Value::String(k)) if matches!(k.as_str(), "diagnose" | "propose" | "patch") => {
            k.clone()
        }
        _ => return Err(bad_request("kind must be diagnose, propose or patch.")),
    };
    let refs = match m.get("refs") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|r| r.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| bad_request("refs must be an array of strings."))?,
        Some(_) => return Err(bad_request("refs must be an array of strings.")),
    };
    let note = match m.get("note") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(bad_request("note must be a string or null.")),
    };
    Ok(TaskRequest { kind, refs, note })
}

// ---------------------------------------------------------------- SSE reader

/// One item from an upstream `text/event-stream`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseItem {
    /// A dispatched event's `data` (multiple `data:` lines joined by `\n`).
    Data(String),
    /// A comment line (`: keep-alive`).
    Comment,
}

/// Incremental `text/event-stream` reader. Only `data:` and comments matter
/// (`111-agent` sends no `event:`/`id:`); lines end in LF or CRLF. Lines are
/// decoded only once complete, so chunks may split anywhere (inside a JSON
/// value or a UTF-8 sequence).
#[derive(Debug, Default)]
pub struct SseReader {
    buf: Vec<u8>,
    data: Option<String>,
}

impl SseReader {
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseItem>, String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut start = 0;
        while let Some(nl) = self.buf[start..].iter().position(|&b| b == b'\n') {
            let end = start + nl;
            let mut line = &self.buf[start..end];
            start = end + 1;
            if let Some(l) = line.strip_suffix(b"\r") {
                line = l;
            }
            if line.is_empty() {
                if let Some(d) = self.data.take() {
                    out.push(SseItem::Data(d));
                }
                continue;
            }
            if line[0] == b':' {
                out.push(SseItem::Comment);
                continue;
            }
            let line = String::from_utf8_lossy(line);
            let (field, value) = match line.split_once(':') {
                Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                None => (line.as_ref(), ""),
            };
            if field == "data" {
                let d = match &mut self.data {
                    Some(d) => {
                        d.push('\n');
                        d
                    }
                    None => self.data.insert(String::new()),
                };
                d.push_str(value);
                if d.len() > MAX_SSE {
                    return Err("upstream event too large".into());
                }
            }
        }
        self.buf.drain(..start);
        if self.buf.len() > MAX_SSE {
            return Err("upstream line too long".into());
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------- chat stream

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ToolTrace {
    #[serde(default)]
    name: String,
    #[serde(default)]
    ok: bool,
}

fn sse_frame(event: &str, data: &impl Serialize) -> Bytes {
    let data = serde_json::to_string(data).unwrap_or_else(|_| "{}".into());
    Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
}

/// `event: error` (`SseChatError`) frame.
pub fn chat_error_frame(error: &str) -> Bytes {
    #[derive(Serialize)]
    struct E<'a> {
        error: &'a str,
        code: &'static str,
    }
    sse_frame(
        "error",
        &E {
            error,
            code: "upstream_error",
        },
    )
}

const KEEPALIVE_FRAME: &[u8] = b": keep-alive\n\n";

/// Upstream chat SSE → contract chat SSE, frame by frame; the agent's `message`
/// frames are kept for the store, never forwarded (§2.3 rule 3).
#[derive(Debug)]
pub struct ChatTranslator {
    sse: SseReader,
    conversation_id: String,
    terminal: bool,
    done: bool,
    turn: TurnMessages,
}

impl ChatTranslator {
    /// `conversation_id` fills a `done` frame that lacks one.
    pub fn new(conversation_id: &str) -> Self {
        ChatTranslator {
            sse: SseReader::default(),
            conversation_id: conversation_id.to_string(),
            terminal: false,
            done: false,
            turn: TurnMessages::default(),
        }
    }

    /// Saw `done`, `error`, `[DONE]` or a fatal parse error: nothing follows.
    pub fn is_terminal(&self) -> bool {
        self.terminal
    }

    /// Saw the agent's `done`: the turn succeeded and its messages are all in
    /// (§2.3 rule 3).
    pub fn saw_done(&self) -> bool {
        self.done
    }

    /// The turn's messages so far, each its serialized JSON, in order; `None`
    /// when they outgrew [`TURN_MAX`] (the turn is not saved).
    pub fn take_messages(&mut self) -> Option<Vec<Vec<u8>>> {
        std::mem::take(&mut self.turn).into_messages()
    }

    /// Translate whatever complete frames `chunk` finishes.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<Bytes> {
        let mut out = Vec::new();
        if self.terminal {
            return out;
        }
        let items = match self.sse.feed(chunk) {
            Ok(items) => items,
            Err(e) => {
                self.terminal = true;
                out.push(chat_error_frame(&e));
                return out;
            }
        };
        for item in items {
            match item {
                SseItem::Comment => out.push(Bytes::from_static(KEEPALIVE_FRAME)),
                SseItem::Data(d) if d.trim() == "[DONE]" => self.terminal = true,
                SseItem::Data(d) => out.extend(self.translate(&d)),
            }
            if self.terminal {
                break;
            }
        }
        out
    }

    fn translate(&mut self, data: &str) -> Option<Bytes> {
        let mut v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("111 relay: skipping unreadable chat frame: {e}");
                return None;
            }
        };
        if v.get("type").and_then(Value::as_str) == Some("message") {
            // §2.3 rules 2-3: kept for the store, never forwarded to the browser
            self.turn.push(v.get_mut("message").map(Value::take));
            return None;
        }
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("");
        match s("type") {
            "delta" => Some(sse_frame("token", &json!({ "text": s("text") }))),
            "tool_call" => Some(sse_frame("tool", &json!({ "name": s("name") }))),
            "done" => {
                #[derive(Serialize)]
                struct Done<'a> {
                    conversation_id: &'a str,
                    reply: &'a str,
                    tool_trace: Vec<ToolTrace>,
                }
                self.terminal = true;
                self.done = true;
                let conversation_id = match s("conversation_id") {
                    "" => self.conversation_id.as_str(),
                    id => id,
                };
                let tool_trace = v
                    .get("tool_trace")
                    .cloned()
                    .and_then(|t| serde_json::from_value(t).ok())
                    .unwrap_or_default();
                Some(sse_frame(
                    "done",
                    &Done {
                        conversation_id,
                        reply: s("reply"),
                        tool_trace,
                    },
                ))
            }
            "error" => {
                self.terminal = true;
                let e = match s("error") {
                    "" => "the agent reported an error",
                    e => e,
                };
                Some(chat_error_frame(e))
            }
            _ => None, // unknown frame type: forward-compatible skip
        }
    }
}

// ---------------------------------------------------------------- the store (Layer 8 §2.3)

/// A turn's messages as the agent hands them back (§2.3 rules 2-3): each one's
/// serialized JSON, in order, at most [`TURN_MAX`] together.
#[derive(Debug, Default)]
struct TurnMessages {
    messages: Vec<Vec<u8>>,
    bytes: usize,
    over: bool,
    skipped: usize,
}

impl TurnMessages {
    /// One message: kept when it is an object with a known `role` and at most
    /// [`STORED_MESSAGE_MAX`] as JSON, else skipped (a turn's tool result and its call
    /// stay paired by the agent on the next turn, §2.3 rule 2).
    fn push(&mut self, message: Option<Value>) {
        if self.over {
            return;
        }
        let Some(body) = message.as_ref().and_then(stored_message) else {
            self.skipped += 1;
            return;
        };
        self.bytes = self.bytes.saturating_add(body.len());
        if self.bytes > TURN_MAX {
            self.over = true;
            self.messages = Vec::new();
            return;
        }
        self.messages.push(body);
    }

    /// The messages, or `None` when the turn outgrew [`TURN_MAX`].
    fn into_messages(self) -> Option<Vec<Vec<u8>>> {
        if self.skipped > 0 {
            eprintln!(
                "111 relay: skipped {} chat message(s) the agent sent that are not message \
                 objects or are over {STORED_MESSAGE_MAX} bytes",
                self.skipped
            );
        }
        (!self.over).then_some(self.messages)
    }
}

/// Whether `v` is a message the store keeps (`API` `ChatHistory`): a JSON
/// object whose `role` is one of [`ROLES`].
fn is_message(v: &Value) -> bool {
    v.as_object()
        .and_then(|m| m.get("role"))
        .and_then(Value::as_str)
        .is_some_and(|role| ROLES.contains(&role))
}

/// A message as it is stored and sent back in `history`: a message object
/// ([`is_message`]) serialized compactly, at most [`STORED_MESSAGE_MAX`].
fn stored_message(v: &Value) -> Option<Vec<u8>> {
    if !is_message(v) {
        return None;
    }
    let body = serde_json::to_vec(v).ok()?;
    (body.len() <= STORED_MESSAGE_MAX).then_some(body)
}

/// The one field a stored body is checked for ([`is_stored_message`]); the
/// rest is skipped by the parser, never built.
#[derive(Deserialize)]
struct RoleOnly {
    role: String,
}

/// Whether a stored body is a message object ([`is_message`]), checked without
/// building its tree: JSON throughout, an object, a `role` among [`ROLES`].
fn is_stored_message(raw: &[u8]) -> bool {
    raw.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{')
        && serde_json::from_slice::<RoleOnly>(raw).is_ok_and(|m| ROLES.contains(&m.role.as_str()))
}

/// The newest whole messages of `stream`, oldest first, as one JSON array of at
/// most `budget` bytes (§2.3 rules 1 and 5): the stream read by `seq`
/// descending and left at the first message that does not fit, so the work is
/// bounded by `budget`, never by the conversation's length; the stored bytes
/// are spliced as they are, so the array's length is exactly what was counted.
/// A stored body that is not a message object is passed over, its bytes (one
/// at least) counted against the bound all the same. So is a body no window of
/// `budget` can hold (over `budget - 2`, [`STORED_MESSAGE_MAX`] for `history`),
/// unread and counted as one byte: a message another writer stored whole
/// ([`STORED_MESSAGE_MAX`]) never keeps the window from the messages before it,
/// and the agent pairs what is left (§2.3 rule 2, `A/src/chat.rs` `paired`).
fn newest_messages(c: &Connection, stream: &str, budget: usize) -> Result<Vec<u8>, StateError> {
    let item_max = i64::try_from(budget.saturating_sub(2)).unwrap_or(i64::MAX);
    let mut st = c.prepare_cached(NEWEST)?;
    let mut rows = st.query(rusqlite::params![stream, item_max])?;
    let mut kept: Vec<Vec<u8>> = Vec::new();
    let mut used = 2usize; // `[` and `]`
    while let Some(row) = rows.next()? {
        let raw = match row.get_ref(0)? {
            ValueRef::Blob(raw) => raw,
            ValueRef::Null => b"",
            _ => return Err(StateError::Corrupt("chat message")),
        };
        let message = is_stored_message(raw);
        let cost = if message {
            raw.len().saturating_add(usize::from(!kept.is_empty()))
        } else {
            raw.len().saturating_add(1)
        };
        if used.saturating_add(cost) > budget {
            break;
        }
        used += cost;
        if message {
            kept.push(raw.to_vec());
        }
    }
    let mut out = Vec::with_capacity(used);
    out.push(b'[');
    for (i, m) in kept.iter().rev().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(m);
    }
    out.push(b']');
    Ok(out)
}

/// The conversations the store holds (§2.3 rule 6).
fn conversation_count(svc: &StateService) -> Result<u64, StateError> {
    svc.store().read(|c| {
        let n: i64 = c
            .prepare_cached(CONVERSATIONS)?
            .query_row([CONVERSATIONS_NS], |r| r.get(0))?;
        Ok(u64::try_from(n).unwrap_or(0))
    })
}

/// The node-state store's service: an `StateService` in `ApiState`'s ext (tests
/// insert one), else the daemon's ([`StateService::current`]); `None` when no
/// store was started.
fn state_service(api: &ApiState) -> Option<StateService> {
    api.ext::<StateService>().or_else(StateService::current)
}

/// A turn's hold on the store (§2.2 rule 7; §4.4): the store kept open and the
/// conversation kept from every reclaim until the turn's task ends.
struct TurnStore {
    svc: Option<StateService>,
    id: String,
    _hold: Option<Hold>,
    _in_use: Option<InUse>,
}

impl TurnStore {
    /// The turn begins: the hold and the in-use mark, then the `history` window
    /// (§2.3 rule 1). Any failure reads as `[]`: the turn is still answered
    /// (§2.2 rule 8), and a store closed for the run saves nothing.
    fn begin(svc: Option<StateService>, id: &str) -> (TurnStore, Vec<u8>) {
        let mut ts = TurnStore {
            svc: None,
            id: id.to_string(),
            _hold: None,
            _in_use: None,
        };
        let Some(svc) = svc else {
            return (ts, b"[]".to_vec());
        };
        ts._hold = Some(svc.store().hold());
        ts._in_use = svc.in_use(CONVERSATIONS_NS, id).ok();
        let stream = stream_of(CONVERSATIONS_NS, id);
        let history = match svc
            .store()
            .read(|c| newest_messages(c, &stream, HISTORY_MAX))
        {
            Ok(h) => h,
            Err(StateError::Unavailable(r)) if r.is_sticky() => {
                eprintln!("111 relay: chat turns are answered and not saved: {r}");
                return (ts, b"[]".to_vec());
            }
            Err(e) => {
                eprintln!("111 relay: chat history unread ({e}); the turn is sent without it");
                b"[]".to_vec()
            }
        };
        ts.svc = Some(svc);
        (ts, history)
    }

    /// §2.3 rule 3: the turn's messages appended and the head's `seq` bumped,
    /// the head first (a stream lives with its record), in one `NORMAL`
    /// transaction. Not saved (§2.2 rule 8, §4.5): no store, the `agent` class
    /// `full`, or a turn over [`TURN_MAX`]; nothing to append writes nothing.
    fn save(&self, messages: Option<Vec<Vec<u8>>>) {
        let Some(svc) = &self.svc else { return };
        let Some(messages) = messages else {
            eprintln!("111 relay: a chat turn was answered and not saved: over {TURN_MAX} bytes");
            return;
        };
        if messages.is_empty() {
            return;
        }
        if svc.is_full(Class::Agent) {
            eprintln!("111 relay: a chat turn was answered and not saved: the agent class is full");
            return;
        }
        let res = svc
            .store()
            .write(Durability::Normal, |w| -> Result<(), ServiceError> {
                let ops = Ops::new(w);
                let (state, body) = match ops.get(CONVERSATIONS_NS, &self.id)? {
                    Some(head) => (head.state, head.body),
                    None => (CONVERSATION_STATE.to_string(), HEAD_BODY.to_vec()),
                };
                ops.put(CONVERSATIONS_NS, &self.id, &state, &body)?;
                let stream = stream_of(CONVERSATIONS_NS, &self.id);
                for m in &messages {
                    ops.append(&stream, m)?;
                }
                Ok(())
            });
        if let Err(e) = res {
            eprintln!("111 relay: a chat turn was answered and not saved: {e}");
        }
    }
}

/// The body forwarded to the agent (§2.3 rule 1): the validated request and
/// `history`, always present.
#[derive(Serialize)]
struct Forward<'a, H: Serialize> {
    conversation_id: &'a str,
    message: &'a str,
    stream: bool,
    history: H,
}

/// The forwarded body, `window` ([`newest_messages`]) spliced in as `history`
/// byte for byte; `[]` should it not read as JSON.
fn forward_body(req: &ChatRequest, window: &[u8]) -> Vec<u8> {
    let body = match serde_json::from_slice::<&RawValue>(window) {
        Ok(history) => serde_json::to_vec(&Forward {
            conversation_id: &req.conversation_id,
            message: &req.message,
            stream: req.stream,
            history,
        }),
        Err(_) => serde_json::to_vec(&Forward {
            conversation_id: &req.conversation_id,
            message: &req.message,
            stream: req.stream,
            history: [(); 0],
        }),
    };
    body.unwrap_or_default()
}

// ---------------------------------------------------------------- an agent body, byte for byte

/// One member of a JSON object's text: its key (escapes decoded), where the
/// member starts (its key's opening quote) and where its value lies.
#[derive(Debug)]
struct Member {
    key: String,
    start: usize,
    value: Range<usize>,
}

/// A JSON object's members as the parser meets them, order and duplicates
/// kept, each value borrowed from the text it was read from.
struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = Members<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Members<'de>, A::Error> {
                let mut out = Vec::new();
                while let Some(member) = map.next_entry::<String, &'de RawValue>()? {
                    out.push(member);
                }
                Ok(Members(out))
            }
        }
        d.deserialize_map(Object)
    }
}

/// The first index at or after `at` that is not JSON's insignificant
/// whitespace (RFC 8259 §2).
fn skip_ws(text: &[u8], mut at: usize) -> usize {
    while matches!(text.get(at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        at += 1;
    }
    at
}

/// `text`, one JSON object, as its `{` and its members located in it, in
/// order: what lets a member be cut, or a value replaced, and every other byte
/// kept (§2.3 rules 3 and 6: the browser's answer is the agent's). `None` when
/// `text` is not one JSON object.
fn object_members(text: &[u8]) -> Option<(usize, Vec<Member>)> {
    let Members(entries) = serde_json::from_slice(text).ok()?;
    let open = skip_ws(text, 0);
    if text.get(open) != Some(&b'{') {
        return None;
    }
    let base = text.as_ptr() as usize;
    let mut members = Vec::with_capacity(entries.len());
    let mut after = open + 1;
    for (i, (key, raw)) in entries.into_iter().enumerate() {
        let mut start = skip_ws(text, after);
        if i > 0 {
            if text.get(start) != Some(&b',') {
                return None;
            }
            start = skip_ws(text, start + 1);
        }
        let from = (raw.get().as_ptr() as usize).checked_sub(base)?;
        let to = from
            .checked_add(raw.get().len())
            .filter(|to| *to <= text.len())?;
        if text.get(start) != Some(&b'"') || from <= start {
            return None;
        }
        members.push(Member {
            key,
            start,
            value: from..to,
        });
        after = to;
    }
    Some((open, members))
}

/// `text` with each range of `edits` (in order, none overlapping the next)
/// replaced by its bytes.
fn splice(text: &[u8], edits: &[(Range<usize>, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    for (range, with) in edits {
        out.extend_from_slice(text.get(at..range.start).unwrap_or_default());
        out.extend_from_slice(with);
        at = range.end;
    }
    out.extend_from_slice(text.get(at..).unwrap_or_default());
    out
}

/// `object` (a JSON object's text) without its `name` members, every other byte
/// kept, and the values cut out, in order (§2.3 rule 3: `messages` stripped and
/// the browser's answer otherwise the agent's). `None` when `object` is not one
/// JSON object or has no `name` member: it passes as it is.
fn cut_member<'a>(object: &'a [u8], name: &str) -> Option<(Vec<u8>, Vec<&'a [u8]>)> {
    let (_, members) = object_members(object)?;
    let cut: Vec<bool> = members.iter().map(|m| m.key == name).collect();
    if !cut.contains(&true) {
        return None;
    }
    let mut edits = Vec::new();
    // A leading run of cut members goes up to the next member's key (its comma
    // with it), or up to the last value when every member goes.
    let lead = cut.iter().take_while(|c| **c).count();
    let last_cut = lead.checked_sub(1).and_then(|i| members.get(i));
    if let (Some(first), Some(last)) = (members.first(), last_cut) {
        let end = members.get(lead).map_or(last.value.end, |next| next.start);
        edits.push((first.start..end, Vec::new()));
    }
    // Any later one goes from the end of the value before it (its comma with it).
    for (pair, gone) in members.windows(2).zip(cut.iter().skip(1)).skip(lead) {
        if let ([before, this], true) = (pair, *gone) {
            edits.push((before.value.end..this.value.end, Vec::new()));
        }
    }
    let values = members
        .iter()
        .zip(&cut)
        .filter(|(_, gone)| **gone)
        .filter_map(|(m, _)| object.get(m.value.clone()))
        .collect();
    Some((splice(object, &edits), values))
}

/// `object` (a JSON object's text) with every `name` member's value replaced by
/// `value`, or `name` added after its last member when it has none; every
/// other byte kept (§2.3 rule 6). `None` when `object` is not one JSON object.
fn set_member(object: &[u8], name: &str, value: &[u8]) -> Option<Vec<u8>> {
    let (open, members) = object_members(object)?;
    let mut edits: Vec<(Range<usize>, Vec<u8>)> = members
        .iter()
        .filter(|m| m.key == name)
        .map(|m| (m.value.clone(), value.to_vec()))
        .collect();
    if edits.is_empty() {
        let (at, comma) = members
            .last()
            .map_or((open + 1, ""), |m| (m.value.end, ","));
        let key = serde_json::to_string(name).ok()?;
        let mut member = format!("{comma}{key}:").into_bytes();
        member.extend_from_slice(value);
        edits.push((at..at, member));
    }
    Some(splice(object, &edits))
}

// ---------------------------------------------------------------- chat relay task

/// What one turn's relay task needs (§2.3 rule 4).
struct Turn {
    req: ChatRequest,
    target: Target,
    cfg: Arc<RelayConfig>,
    svc: Option<StateService>,
}

/// The browser's side of a streamed turn (§2.3 rule 4): a channel the relay
/// task feeds. A browser that is gone, or owed more than
/// [`BROWSER_BACKLOG_MAX`], is let go; the task drains the turn all the same.
struct Browser {
    tx: Option<mpsc::UnboundedSender<Bytes>>,
    backlog: Arc<AtomicUsize>,
}

impl Browser {
    fn send(&mut self, frame: Bytes) {
        let Some(tx) = &self.tx else { return };
        let n = frame.len();
        if self.backlog.load(SeqCst).saturating_add(n) > BROWSER_BACKLOG_MAX {
            self.tx = None;
            return;
        }
        self.backlog.fetch_add(n, SeqCst);
        if tx.send(frame).is_err() {
            self.tx = None;
        }
    }
}

/// The browser's body: the frames the relay task sends, until it ends.
fn browser_stream(rx: mpsc::UnboundedReceiver<Bytes>, backlog: Arc<AtomicUsize>) -> Body {
    let s = futures_util::stream::unfold((rx, backlog), |(mut rx, backlog)| async move {
        let frame = rx.recv().await?;
        backlog.fetch_sub(frame.len(), SeqCst);
        Some((Ok::<_, Infallible>(frame), (rx, backlog)))
    });
    Body::from_stream(s)
}

/// A streamed turn's relay task (§2.3 rules 1, 3, 4): reads `history`, sends
/// the turn, answers `head` (the stream started, or the problem), then drains
/// the agent's stream to its end or the deadline, feeding the browser and
/// saving the turn on `done` before the browser's `done`.
async fn relay_stream(
    turn: Turn,
    head: oneshot::Sender<Result<(), Problem>>,
    mut browser: Browser,
) {
    let start = Instant::now();
    let id = turn.req.conversation_id.clone();
    let (store, history) = TurnStore::begin(turn.svc, &id);
    let fwd = forward_body(&turn.req, &history);
    drop(history);
    let head_deadline = start + turn.cfg.request_timeout;
    let resp = http_async::send(
        &turn.target,
        Method::POST,
        "/v1/chat",
        Some(fwd),
        turn.cfg.connect_timeout,
        head_deadline,
    )
    .await;
    let mut up = match resp {
        Ok(r) => r,
        Err(e) => {
            let _ = head.send(Err(transport_problem(e)));
            return;
        }
    };
    if up.status != StatusCode::OK || up.media_type().as_deref() != Some("text/event-stream") {
        let status = up.status;
        let problem = match up.read_to_end(MAX_BODY, head_deadline).await {
            Err(e) => transport_problem(e),
            Ok(_) if status.is_success() => upstream_error(
                StatusCode::BAD_GATEWAY,
                "111-agent did not stream the reply.",
            ),
            Ok(b) => upstream_problem(status, &b),
        };
        let _ = head.send(Err(problem));
        return;
    }
    if head.send(Ok(())).is_err() {
        browser.tx = None; // the browser left before the stream began
    }
    let mut tr = ChatTranslator::new(&id);
    let deadline = start + turn.cfg.stream_timeout;
    while !tr.is_terminal() {
        let frames = match tokio::time::timeout_at(deadline, up.chunk()).await {
            Ok(Some(Ok(bytes))) => tr.feed(&bytes),
            Ok(None) | Ok(Some(Err(_))) => {
                tr.terminal = true;
                vec![chat_error_frame("stream ended")]
            }
            Err(_) => {
                tr.terminal = true;
                vec![chat_error_frame("stream timed out")]
            }
        };
        if tr.saw_done() {
            store.save(tr.take_messages());
        }
        for f in frames {
            browser.send(f);
        }
    }
    // the upstream connection closes here, the browser's stream when `browser` goes
}

/// A `stream: false` turn's relay task (§2.3 rules 1, 3, 4): the exchange, the
/// turn saved from the answer's `messages`, then the answer without them to
/// `out` (whoever still waits for it), its other bytes the agent's ([`cut_member`];
/// an answer with no `messages` passes as it is). Two `messages` members make
/// the turn unknowable: both are stripped and nothing is saved.
async fn relay_json(turn: Turn, out: oneshot::Sender<Response>) {
    let deadline = Instant::now() + turn.cfg.stream_timeout;
    let (store, history) = TurnStore::begin(turn.svc, &turn.req.conversation_id);
    let fwd = forward_body(&turn.req, &history);
    drop(history);
    let res = exchange_with(
        &turn.target,
        &turn.cfg,
        Method::POST,
        "/v1/chat",
        Some(fwd),
        deadline,
    )
    .await;
    let resp = match res {
        Err(p) => p.into_response(),
        Ok((status, bytes)) => {
            let mut turn = TurnMessages::default();
            let body = match cut_member(&bytes, "messages") {
                None => bytes,
                Some((body, values)) => {
                    match values.as_slice() {
                        [one] => match serde_json::from_slice::<Vec<Value>>(one) {
                            Ok(messages) => messages.into_iter().for_each(|m| turn.push(Some(m))),
                            Err(_) => turn.push(None),
                        },
                        _ => turn.push(None),
                    }
                    body
                }
            };
            store.save(turn.into_messages());
            json_response(status, body)
        }
    };
    let _ = out.send(resp);
}

/// The relay task went away without an answer (it panicked).
fn relay_lost() -> Response {
    Problem::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "The agent relay failed.",
    )
    .into_response()
}

async fn chat(State(api): State<Arc<ApiState>>, body: Bytes) -> Response {
    let req = match parse_chat(&body) {
        Ok(r) => r,
        Err(p) => return p.into_response(),
    };
    let cfg = config(&api);
    let target = match upstream(&api, &cfg) {
        Ok(t) => t,
        Err(p) => return p.into_response(),
    };
    let turn = Turn {
        req,
        target,
        cfg,
        svc: state_service(&api),
    };
    if !turn.req.stream {
        let (tx, rx) = oneshot::channel();
        tokio::spawn(relay_json(turn, tx));
        return rx.await.unwrap_or_else(|_| relay_lost());
    }
    let (frames, rx) = mpsc::unbounded_channel();
    let backlog = Arc::new(AtomicUsize::new(0));
    let browser = Browser {
        tx: Some(frames),
        backlog: Arc::clone(&backlog),
    };
    let (head_tx, head_rx) = oneshot::channel();
    tokio::spawn(relay_stream(turn, head_tx, browser));
    match head_rx.await {
        Ok(Ok(())) => {}
        Ok(Err(p)) => return p.into_response(),
        Err(_) => return relay_lost(),
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(browser_stream(rx, backlog))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `GET /api/v1/chat/history` from the store (§2.3 rule 5): shape unchanged,
/// the agent not asked; `503 store_unavailable` while the store is
/// unavailable. A read: it writes nothing (§2.2 rule 9).
async fn history(State(api): State<Arc<ApiState>>, RawQuery(q): RawQuery) -> Response {
    let id = q
        .as_deref()
        .unwrap_or("")
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| *k == "conversation_id")
        .map(|(_, v)| v);
    let id = match id {
        Some(id) if proposals::valid_id(id) => id,
        Some(_) => {
            return bad_request("conversation_id must match ^[A-Za-z0-9_-]{1,128}$.")
                .into_response()
        }
        None => return bad_request("conversation_id is required.").into_response(),
    };
    let Some(svc) = state_service(&api) else {
        return store_unavailable("The node-state store was not started.").into_response();
    };
    let stream = stream_of(CONVERSATIONS_NS, id);
    match svc
        .store()
        .read(|c| newest_messages(c, &stream, HISTORY_READ_MAX))
    {
        Ok(window) => json_response(StatusCode::OK, history_body(id, &window)),
        Err(StateError::Unavailable(r)) => store_unavailable(r.to_string()).into_response(),
        Err(e) => store_failed(e.to_string()).into_response(),
    }
}

/// `ChatHistory` (`API`): `window` ([`newest_messages`]) spliced in as
/// `messages` byte for byte; `[]` should it not read as JSON.
fn history_body(id: &str, window: &[u8]) -> Vec<u8> {
    #[derive(Serialize)]
    struct ChatHistory<'a, M: Serialize> {
        schema: u8,
        conversation_id: &'a str,
        messages: M,
    }
    let body = match serde_json::from_slice::<&RawValue>(window) {
        Ok(messages) => serde_json::to_vec(&ChatHistory {
            schema: 1,
            conversation_id: id,
            messages,
        }),
        Err(_) => serde_json::to_vec(&ChatHistory {
            schema: 1,
            conversation_id: id,
            messages: [(); 0],
        }),
    };
    body.unwrap_or_default()
}

/// The agent's status relayed, its `conversations` the store's count (§2.3
/// rule 6); with the store closed for the run, or a count that fails, the
/// agent's own figure passes.
async fn agent_status(State(api): State<Arc<ApiState>>) -> Response {
    let cfg = config(&api);
    let target = match upstream(&api, &cfg) {
        Ok(t) => t,
        Err(p) => return p.into_response(),
    };
    let deadline = Instant::now() + cfg.request_timeout;
    match exchange_with(
        &target,
        &cfg,
        Method::GET,
        "/v1/agent/status",
        None,
        deadline,
    )
    .await
    {
        Ok((status, bytes)) => json_response(status, with_store_count(state_service(&api), bytes)),
        Err(p) => p.into_response(),
    }
}

/// `body` (the agent's `AgentStatus`) with `conversations` replaced by the
/// store's count (§2.3 rule 6), every other byte the agent's ([`set_member`]);
/// unchanged when there is no count to give or `body` is not an object.
fn with_store_count(svc: Option<StateService>, body: Vec<u8>) -> Vec<u8> {
    let Some(svc) = svc else { return body };
    if svc.store().unavailable().is_some_and(|r| r.is_sticky()) {
        return body;
    }
    match conversation_count(&svc) {
        Ok(n) => set_member(&body, "conversations", n.to_string().as_bytes()).unwrap_or(body),
        Err(e) => {
            eprintln!("111 relay: the store's conversation count is unread: {e}");
            body
        }
    }
}

async fn agent_task(State(api): State<Arc<ApiState>>, body: Bytes) -> Response {
    let req = match parse_task(&body) {
        Ok(r) => r,
        Err(p) => return p.into_response(),
    };
    let cfg = config(&api);
    let fwd = serde_json::to_vec(&req).unwrap_or_default();
    respond(
        exchange(
            &api,
            Method::POST,
            "/v1/agent/task",
            Some(fwd),
            cfg.request_timeout,
        )
        .await,
    )
}

pub fn router() -> ApiRouter {
    axum::Router::new()
        .route("/api/v1/chat", post(chat))
        .route("/api/v1/chat/history", get(history))
        .route("/api/v1/agent/status", get(agent_status))
        .route("/api/v1/agent/task", post(agent_task))
}

// ---------------------------------------------------------------- events

/// Dedupe of upstream journal frames on `seq` across reconnects.
///
/// Within one connection upstream `seq` strictly increases; each reconnect
/// replays the last [`UPSTREAM_REPLAY`] frames. A frame is new iff its seq is
/// above the last one seen — unless the upstream journal was reset (state
/// wiped): a remembered seq arriving with a different `ts`, or the first frame
/// of a connection more than a replay window below the last seen seq, means
/// the journal restarted, and the dedupe resyncs from it.
#[derive(Debug, Default)]
pub struct Dedupe {
    last: Option<u64>,
    recent: VecDeque<(u64, String)>,
}

const DEDUPE_WINDOW: usize = 64;

impl Dedupe {
    /// Should this frame be republished? `first_on_conn`: it is the first
    /// frame of a fresh upstream connection.
    pub fn accept(&mut self, seq: u64, ts: &str, first_on_conn: bool) -> bool {
        if let Some(last) = self.last {
            if seq <= last {
                let reset = match self.recent.iter().find(|(s, _)| *s == seq) {
                    Some((_, seen)) => seen != ts,
                    None => first_on_conn && seq + UPSTREAM_REPLAY <= last,
                };
                if !reset {
                    return false;
                }
                eprintln!(
                    "111 relay: 111-agent event journal restarted (seq {seq} after {last}); resyncing"
                );
                self.recent.clear();
            }
        }
        self.last = Some(seq);
        self.recent.push_back((seq, ts.to_string()));
        if self.recent.len() > DEDUPE_WINDOW {
            self.recent.pop_front();
        }
        true
    }
}

/// Was this event emitted after the subscriber started (minus slack)?
/// Unparsable timestamps count as fresh.
fn is_fresh(ts: &str, started: OffsetDateTime) -> bool {
    match OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339) {
        Ok(at) => at >= started - FRESH_SLACK,
        Err(_) => true,
    }
}

/// Handle one upstream events `data` payload.
fn on_agent_frame(
    api: &ApiState,
    data: &str,
    dedupe: &mut Dedupe,
    first_on_conn: &mut bool,
    started: OffsetDateTime,
) {
    let v: Value = match serde_json::from_str(data) {
        Ok(v @ Value::Object(_)) => v,
        _ => {
            eprintln!("111 relay: skipping unreadable agent event");
            return;
        }
    };
    let Some(seq) = v.get("seq").and_then(Value::as_u64) else {
        eprintln!("111 relay: skipping agent event without seq");
        return;
    };
    let ts = v.get("ts").and_then(Value::as_str).unwrap_or("");
    let first = std::mem::replace(first_on_conn, false);
    if !dedupe.accept(seq, ts, first) {
        return;
    }
    api.events.publish("agent", &v);
    let kind = v.get("kind").and_then(Value::as_str).unwrap_or("");
    // Layer 8 §2.4 rule 2 (row D6): the spool's one hand-off rule. The file the
    // event names goes into the node-state store, never gated on `is_fresh`,
    // and before the frame below: a browser that reads the proposal on its
    // frame finds it where the hand-off left it.
    if spool::hands_over(kind) {
        if let Some(svc) = state_service(api) {
            spool::on_event(&svc, &api.layout.root, kind, v.get("detail"));
        }
    }
    let pid = v
        .get("detail")
        .and_then(|d| d.get("proposal_id"))
        .and_then(Value::as_str);
    let names_proposal = matches!(kind, "proposal.written" | "task.done");
    if let Some(pid) = pid.filter(|_| names_proposal && is_fresh(ts, started)) {
        match proposals::summary(&api.layout, pid) {
            Some(frame) => {
                api.events.publish("proposal", &frame);
            }
            None => eprintln!("111 relay: {kind} names proposal {pid:?}, but it is unreadable"),
        }
    }
}

/// One subscription until upstream closes (`Ok`) or fails. `connected` is set
/// once the stream head arrived (the backoff resets after such a session).
async fn events_session(
    api: &ApiState,
    target: &Target,
    cfg: &RelayConfig,
    dedupe: &mut Dedupe,
    started: OffsetDateTime,
    connected: &mut bool,
) -> Result<(), String> {
    let deadline = Instant::now() + cfg.request_timeout;
    let mut resp = http_async::send(
        target,
        Method::GET,
        "/v1/agent/events",
        None,
        cfg.connect_timeout,
        deadline,
    )
    .await
    .map_err(|e| e.to_string())?;
    if !resp.status.is_success() || resp.media_type().as_deref() != Some("text/event-stream") {
        return Err(format!("unexpected answer {}", resp.status.as_u16()));
    }
    *connected = true;
    // Layer 8 §2.4 rule 2 (row D6): every (re)subscription sweeps the spool, so
    // a file whose event was missed (the replay holds only the last
    // [`UPSTREAM_REPLAY`]) is taken whatever its time.
    if let Some(svc) = state_service(api) {
        spool::sweep_with(&svc, &api.layout.root);
    }
    let mut sse = SseReader::default();
    let mut first = true;
    loop {
        let chunk = match tokio::time::timeout(cfg.events_idle, resp.chunk()).await {
            Err(_) => return Err("silent too long".into()),
            Ok(None) => return Ok(()),
            Ok(Some(Err(e))) => return Err(e.to_string()),
            Ok(Some(Ok(b))) => b,
        };
        for item in sse.feed(&chunk)? {
            if let SseItem::Data(d) = item {
                on_agent_frame(api, &d, dedupe, &mut first, started);
            }
        }
    }
}

async fn events_loop(weak: Weak<ApiState>) {
    let started = OffsetDateTime::now_utc();
    let mut dedupe = Dedupe::default();
    let mut backoff: Option<Duration> = None;
    let mut last_err: Option<String> = None;
    loop {
        let Some(api) = weak.upgrade() else { return };
        let cfg = config(&api);
        let target = match upstream(&api, &cfg) {
            Ok(t) => t,
            Err(_) => {
                drop(api);
                backoff = None;
                tokio::time::sleep(cfg.absent_poll).await;
                continue;
            }
        };
        let mut connected = false;
        let outcome =
            events_session(&api, &target, &cfg, &mut dedupe, started, &mut connected).await;
        drop(api);
        match outcome {
            Err(e) if last_err.as_deref() != Some(e.as_str()) => {
                eprintln!("111 relay: agent events: {e}; reconnecting with backoff");
                last_err = Some(e);
            }
            Err(_) => {}
            Ok(()) => last_err = None,
        }
        let wait = match backoff {
            Some(b) if !connected => (b * 2).min(cfg.backoff_max),
            _ => cfg.backoff_min,
        };
        backoff = Some(wait);
        tokio::time::sleep(wait).await;
    }
}

/// Start the agent events subscriber (daemon hook in `daemon/mod.rs`, tests).
/// Holds only a weak reference between sessions; abort the handle to stop it.
pub fn start_events(api: &Arc<ApiState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(events_loop(Arc::downgrade(api)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(tr: &mut ChatTranslator, chunks: &[&[u8]]) -> String {
        let mut out = Vec::new();
        for c in chunks {
            for b in tr.feed(c) {
                out.extend_from_slice(&b);
            }
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn sse_reader_handles_splits_crlf_comments_and_multiline() {
        let mut r = SseReader::default();
        assert_eq!(r.feed(b"data: {\"a\"").unwrap(), vec![]);
        assert_eq!(
            r.feed(b":1}\r\n\r\n: keep-alive\n\ndata:x\ndata: y\n\n")
                .unwrap(),
            vec![
                SseItem::Data("{\"a\":1}".into()),
                SseItem::Comment,
                SseItem::Data("x\ny".into()),
            ]
        );
        // non-data fields and an empty data line
        assert_eq!(
            r.feed(b"event: e\nid: 3\nretry: 5\ndata\n\n").unwrap(),
            vec![SseItem::Data(String::new())]
        );
        // a UTF-8 sequence split across chunks decodes intact
        let s = "data: na\u{ef}ve\n\n".as_bytes();
        let cut = s.iter().position(|&b| b == 0xc3).unwrap() + 1;
        assert!(r.feed(&s[..cut]).unwrap().is_empty());
        assert_eq!(
            r.feed(&s[cut..]).unwrap(),
            vec![SseItem::Data("na\u{ef}ve".into())]
        );
        // blank lines without data dispatch nothing
        assert!(r.feed(b"\n\n\n").unwrap().is_empty());
    }

    #[test]
    fn sse_reader_caps_lines() {
        let mut r = SseReader::default();
        assert!(r.feed(&vec![b'x'; MAX_SSE + 1]).is_err());
    }

    #[test]
    fn translator_byte_exact() {
        let mut tr = ChatTranslator::new("conv-1");
        let out = feed_all(
            &mut tr,
            &[
                b"data: {\"type\":\"delta\",\"text\":\"Hel\"}\n\ndata: {\"type\":\"del",
                b"ta\",\"text\":\"lo\\n\"}\n\n:\n\n",
                b"data: {\"type\":\"tool_call\",\"name\":\"kb.read\"}\n\n",
                b"data: {\"type\":\"future\",\"x\":1}\n\ndata: not json\n\n",
                b"data: {\"type\":\"done\",\"reply\":\"Hello\",\"tool_trace\":[{\"name\":\"kb.read\",\"ok\":true}]}\n\n",
                b"data: {\"type\":\"delta\",\"text\":\"after\"}\n\n",
            ],
        );
        assert_eq!(
            out,
            "event: token\ndata: {\"text\":\"Hel\"}\n\n\
             event: token\ndata: {\"text\":\"lo\\n\"}\n\n\
             : keep-alive\n\n\
             event: tool\ndata: {\"name\":\"kb.read\"}\n\n\
             event: done\ndata: {\"conversation_id\":\"conv-1\",\"reply\":\"Hello\",\"tool_trace\":[{\"name\":\"kb.read\",\"ok\":true}]}\n\n"
        );
        assert!(tr.is_terminal());
    }

    #[test]
    fn translator_error_and_done_sentinel() {
        let mut tr = ChatTranslator::new("c");
        let out = feed_all(
            &mut tr,
            &[b"data: {\"type\":\"error\",\"error\":\"boom\"}\n\n"],
        );
        assert_eq!(
            out,
            "event: error\ndata: {\"error\":\"boom\",\"code\":\"upstream_error\"}\n\n"
        );
        assert!(tr.is_terminal());
        let mut tr = ChatTranslator::new("c");
        assert_eq!(feed_all(&mut tr, &[b"data: [DONE]\n\n"]), "");
        assert!(tr.is_terminal());
    }

    #[test]
    fn upstream_error_mapping() {
        let p = upstream_problem(
            StatusCode::SERVICE_UNAVAILABLE,
            br#"{"schema":1,"error":"model unavailable"}"#,
        );
        assert_eq!((p.status, p.code), (503, "model_unavailable"));
        let p = upstream_problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            b"Failed to deserialize: missing field `message`",
        );
        assert_eq!((p.status, p.code), (400, "bad_request"));
        assert_eq!(
            p.detail.as_deref(),
            Some("Failed to deserialize: missing field `message`")
        );
        let p = upstream_problem(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            b"Expected request with `Content-Type: application/json`",
        );
        assert_eq!((p.status, p.code), (400, "bad_request"));
        let p = upstream_problem(
            StatusCode::BAD_REQUEST,
            br#"{"schema":1,"error":"invalid conversation_id"}"#,
        );
        assert_eq!(p.detail.as_deref(), Some("invalid conversation_id"));
        let p = upstream_problem(StatusCode::CONFLICT, br#"{"schema":1,"error":"needs hub"}"#);
        assert_eq!((p.status, p.code), (409, "needs_hub"));
        for s in [500u16, 502, 403, 404] {
            let p = upstream_problem(StatusCode::from_u16(s).unwrap(), b"{\"error\":\"x\"}");
            assert_eq!((p.status, p.code), (502, "upstream_error"), "{s}");
        }
        assert_eq!(
            transport_problem(http_async::Error::Connect("refused".into())).code,
            "agent_unavailable"
        );
        assert_eq!(transport_problem(http_async::Error::Timeout).status, 504);
    }

    #[test]
    fn chat_validation() {
        let ok = parse_chat(br#"{"conversation_id":"conv-1","message":"hi"}"#).unwrap();
        assert_eq!(
            ok,
            ChatRequest {
                conversation_id: "conv-1".into(),
                message: "hi".into(),
                stream: true
            }
        );
        assert!(
            !parse_chat(br#"{"conversation_id":"c","message":"hi","stream":false}"#)
                .unwrap()
                .stream
        );
        let max = format!(
            r#"{{"conversation_id":"c","message":"{}"}}"#,
            "\u{e9}".repeat(MESSAGE_MAX)
        );
        assert!(
            parse_chat(max.as_bytes()).is_ok(),
            "limit counts characters, not bytes"
        );
        let over = format!(
            r#"{{"conversation_id":"c","message":"{}"}}"#,
            "x".repeat(MESSAGE_MAX + 1)
        );
        for bad in [
            "not json".to_string(),
            "[1]".into(),
            r#"{"message":"hi"}"#.into(),
            r#"{"conversation_id":"a/b","message":"hi"}"#.into(),
            r#"{"conversation_id":7,"message":"hi"}"#.into(),
            r#"{"conversation_id":"c"}"#.into(),
            r#"{"conversation_id":"c","message":""}"#.into(),
            r#"{"conversation_id":"c","message":"  \n"}"#.into(),
            r#"{"conversation_id":"c","message":1}"#.into(),
            r#"{"conversation_id":"c","message":"hi","stream":"yes"}"#.into(),
            over,
        ] {
            assert_eq!(
                parse_chat(bad.as_bytes()).unwrap_err().code,
                "bad_request",
                "{bad}"
            );
        }
    }

    #[test]
    fn task_validation() {
        let t = parse_task(br#"{"kind":"diagnose","refs":["a"],"note":null,"x":1}"#).unwrap();
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            json!({"kind":"diagnose","refs":["a"],"note":null})
        );
        for bad in [
            r#"{"kind":"rm -rf"}"#,
            r#"{}"#,
            r#"{"kind":"patch","refs":[1]}"#,
            r#"{"kind":"patch","refs":"a"}"#,
            r#"{"kind":"patch","note":5}"#,
        ] {
            assert_eq!(
                parse_task(bad.as_bytes()).unwrap_err().code,
                "bad_request",
                "{bad}"
            );
        }
    }

    #[test]
    fn dedupe_across_reconnects_and_journal_reset() {
        let mut d = Dedupe::default();
        // first connection: 1, 2, 3
        assert!(d.accept(1, "t1", true));
        assert!(d.accept(2, "t2", false));
        assert!(d.accept(3, "t3", false));
        // reconnect replays 1..3, then 4 is new
        assert!(!d.accept(1, "t1", true));
        assert!(!d.accept(2, "t2", false));
        assert!(!d.accept(3, "t3", false));
        assert!(d.accept(4, "t4", false));
        // journal wiped upstream: seq 1 comes back with a new ts → resync
        assert!(d.accept(1, "t1-new", true));
        assert!(d.accept(2, "t2-new", false));
        assert!(!d.accept(2, "t2-new", true));

        // large journal reset: seq far below the last seen, outside the window
        let mut d = Dedupe::default();
        for s in 1..=500 {
            assert!(d.accept(s, &format!("t{s}"), s == 1));
        }
        assert!(!d.accept(451, "t451", true), "normal replay");
        assert!(!d.accept(420, "t420", false), "in-connection old frame");
        assert!(d.accept(3, "fresh", true), "far below on a new connection");
    }

    #[test]
    fn freshness() {
        let started = OffsetDateTime::parse(
            "2026-10-13T12:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        assert!(is_fresh("2026-10-13T12:00:01Z", started));
        assert!(is_fresh("2026-10-13T11:59:58Z", started), "within slack");
        assert!(!is_fresh("2026-10-13T11:00:00Z", started));
        assert!(is_fresh("garbage", started));
    }

    // ------------------------------------------------ Layer 8 §2.3: chat through 111d (row D5)

    use crate::daemon::dashboard::{ApiConfig, DashboardState};
    use crate::daemon::intelligence::IntelligenceState;
    use crate::daemon::state::{companion, db_path, NodeState};
    use crate::daemon::DaemonLayout;
    use futures_util::StreamExt;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Condvar, Mutex, RwLock};

    /// A scripted `111-agent` (std threads, raw HTTP/1.1): `POST /v1/chat` answers by the
    /// message's first word, echoing the message back in its `message` frames.
    #[derive(Clone, Default)]
    struct Fake {
        port: u16,
        /// Every request: (method, path, body).
        seen: Arc<Mutex<Vec<(String, String, String)>>>,
        /// Opened by the test: a `wait` turn sends its messages and `done` only then.
        gate: Arc<(Mutex<bool>, Condvar)>,
        /// A turn wrote every frame up to its `done` without an error (the relay was reading).
        finished: Arc<AtomicBool>,
    }

    impl Fake {
        fn spawn() -> Fake {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let fake = Fake {
                port: listener.local_addr().unwrap().port(),
                ..Fake::default()
            };
            let f = fake.clone();
            std::thread::spawn(move || {
                for conn in listener.incoming() {
                    let Ok(conn) = conn else { break };
                    let f = f.clone();
                    std::thread::spawn(move || f.handle(conn));
                }
            });
            fake
        }

        fn open_gate(&self) {
            let (open, cv) = &*self.gate;
            *open.lock().unwrap() = true;
            cv.notify_all();
        }

        fn wait_gate(&self) {
            let (open, cv) = &*self.gate;
            let mut g = open.lock().unwrap();
            let until = std::time::Instant::now() + Duration::from_secs(10);
            while !*g && std::time::Instant::now() < until {
                g = cv.wait_timeout(g, Duration::from_millis(50)).unwrap().0;
            }
        }

        /// The chat bodies the relay forwarded, in order.
        fn chat_bodies(&self) -> Vec<Value> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|(m, p, _)| m == "POST" && p == "/v1/chat")
                .map(|(_, _, b)| serde_json::from_str(b).unwrap())
                .collect()
        }

        fn paths(&self) -> Vec<String> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.1.clone())
                .collect()
        }

        fn handle(&self, mut conn: TcpStream) {
            let _ = conn.set_nodelay(true);
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                match conn.read(&mut byte) {
                    Ok(1) => head.push(byte[0]),
                    _ => return,
                }
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let mut first = head.lines().next().unwrap_or("").split_whitespace();
            let method = first.next().unwrap_or("").to_string();
            let path = first.next().unwrap_or("").to_string();
            let len: usize = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse().ok())
                .unwrap_or(0);
            let mut body = vec![0u8; len];
            if conn.read_exact(&mut body).is_err() {
                return;
            }
            let body = String::from_utf8_lossy(&body).into_owned();
            self.seen
                .lock()
                .unwrap()
                .push((method.clone(), path.clone(), body.clone()));
            match (method.as_str(), path.as_str()) {
                ("POST", "/v1/chat") => self.chat(&mut conn, &body),
                ("GET", "/v1/agent/status") => reply(
                    &mut conn,
                    "200 OK",
                    r#"{"schema":1,"state":"local","kb":{"present":true,"entries":3},"conversations":7,"tasks_open":0}"#,
                ),
                _ => reply(
                    &mut conn,
                    "500 Internal Server Error",
                    r#"{"error":"unscripted"}"#,
                ),
            }
        }

        fn chat(&self, conn: &mut TcpStream, body: &str) {
            let req: Value = serde_json::from_str(body).unwrap();
            let id = req["conversation_id"].as_str().unwrap().to_string();
            let msg = req["message"].as_str().unwrap().to_string();
            let word = msg.split_whitespace().next().unwrap_or("").to_string();
            let reply_text = format!("re: {msg}");
            let mut messages = vec![json!({"role": "user", "content": msg})];
            let mut trace = vec![];
            if word == "hello" {
                messages.push(json!({"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "kb.read", "arguments": "{}"}}
                ]}));
                messages.push(
                    json!({"role": "tool", "content": "{\"ok\":true}", "tool_call_id": "c1"}),
                );
                trace.push(json!({"name": "kb.read", "ok": true}));
            }
            if word == "huge" {
                // nine messages of 480 KiB: each one keepable, the turn over 4 MiB
                for _ in 0..9 {
                    messages.push(json!({"role": "tool", "content": "t".repeat(480 * 1024), "tool_call_id": "c9"}));
                }
            }
            messages.push(json!({"role": "assistant", "content": reply_text}));
            let done = json!({"type": "done", "conversation_id": id, "reply": reply_text, "tool_trace": trace});
            if req["stream"] == json!(false) {
                if word == "wait" {
                    self.wait_gate();
                }
                let answer = match word.as_str() {
                    "raw" => raw_answer(&id, &reply_text, Some(&json!(messages).to_string())),
                    "bare" => raw_answer(&id, &reply_text, None),
                    _ => json!({"schema": 1, "conversation_id": id, "reply": reply_text,
                        "tool_trace": trace, "messages": messages})
                    .to_string(),
                };
                reply(conn, "200 OK", &answer);
                self.finished.store(true, SeqCst);
                return;
            }
            let _ = conn.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n",
            );
            let mut ok = chunk(conn, b"data: {\"type\":\"delta\",\"text\":\"re: \"}\n\n");
            if word == "hello" {
                ok &= chunk(
                    conn,
                    b"data: {\"type\":\"tool_call\",\"name\":\"kb.read\"}\n\n",
                );
            }
            if word == "wait" {
                self.wait_gate();
            }
            if word == "boom" {
                let user = json!({"type": "message", "message": messages[0]});
                chunk(conn, format!("data: {user}\n\n").as_bytes());
                chunk(
                    conn,
                    b"data: {\"type\":\"error\",\"error\":\"model failed\"}\n\n",
                );
                let _ = conn.write_all(b"0\r\n\r\n");
                return;
            }
            for m in &messages {
                let frame = json!({"type": "message", "message": m});
                ok &= chunk(conn, format!("data: {frame}\n\n").as_bytes());
            }
            ok &= chunk(conn, format!("data: {done}\n\n").as_bytes());
            self.finished.store(ok, SeqCst);
            chunk(conn, b"data: [DONE]\n\n");
            let _ = conn.write_all(b"0\r\n\r\n");
        }
    }

    /// A non-streamed answer as an agent may write it: its own member order and spacing, a
    /// number past `u64`, a duplicate key; `messages` (when given) its second member.
    fn raw_answer(id: &str, reply_text: &str, messages: Option<&str>) -> String {
        let messages = messages.map_or(String::new(), |m| format!(",\n \"messages\" : {m}"));
        format!(
            "{{ \"schema\": 1,\n \"reply\": {}{messages} , \"conversation_id\": {},\"tool_trace\":[],\
             \"n\":123456789012345678901234567890, \"x\": 1, \"x\": 2.50 }}",
            json!(reply_text),
            json!(id)
        )
    }

    fn reply(conn: &mut TcpStream, status: &str, body: &str) {
        let _ = conn.write_all(
            format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
    }

    /// One HTTP chunk, then a short pause so the relay reads it on its own.
    fn chunk(conn: &mut TcpStream, data: &[u8]) -> bool {
        let ok = conn
            .write_all(format!("{:x}\r\n", data.len()).as_bytes())
            .and_then(|()| conn.write_all(data))
            .and_then(|()| conn.write_all(b"\r\n"))
            .and_then(|()| conn.flush())
            .is_ok();
        std::thread::sleep(Duration::from_millis(5));
        ok
    }

    fn keys() -> mesh111::keys::ModeS {
        mesh111::keys::ModeS::new(zeroize::Zeroizing::new([9u8; 32]), [9 ^ 0x5a; 32])
    }

    /// The store under `root`, keyed; or one with no key (unavailable for the run).
    fn service(root: &std::path::Path, keyed: bool) -> StateService {
        let store = if keyed {
            NodeState::new(root, &keys())
        } else {
            NodeState::without_key(root, "no identity is loaded")
        };
        StateService::of(Arc::new(store))
    }

    /// A `111d` API whose relay dials `fake`, with `svc` as its node-state store.
    fn node(
        fake: &Fake,
        agent: ChildDisplay,
        svc: &StateService,
    ) -> (Arc<ApiState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let layout = DaemonLayout {
            root: dir.path().to_path_buf(),
            etc: dir.path().join("etc"),
        };
        let mut dash = DashboardState::new("2026.12.12");
        dash.intelligence = IntelligenceState {
            agent,
            model_server: ChildDisplay::Running,
            agent_url: Some(format!("http://127.0.0.1:{}", fake.port)),
        };
        let api = ApiState::new(Arc::new(RwLock::new(dash)), ApiConfig::new(layout, false));
        api.insert_ext(Arc::new(RelayConfig {
            request_timeout: Duration::from_secs(5),
            stream_timeout: Duration::from_secs(20),
            ..RelayConfig::default()
        }));
        api.insert_ext(svc.clone());
        (api, dir)
    }

    fn turn_body(id: &str, message: &str, stream: bool) -> Bytes {
        Bytes::from(
            json!({"conversation_id": id, "message": message, "stream": stream}).to_string(),
        )
    }

    async fn text(resp: Response) -> (StatusCode, String) {
        let status = resp.status();
        let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(b.to_vec()).unwrap())
    }

    async fn turn(api: &Arc<ApiState>, id: &str, message: &str) -> String {
        let (status, body) =
            text(chat(State(Arc::clone(api)), turn_body(id, message, true)).await).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn history_of(api: &Arc<ApiState>, id: &str) -> (StatusCode, Value) {
        let q = RawQuery(Some(format!("conversation_id={id}")));
        let (status, body) = text(history(State(Arc::clone(api)), q).await).await;
        (status, serde_json::from_str(&body).unwrap())
    }

    /// The conversation's stored messages, oldest first.
    fn stored(svc: &StateService, id: &str) -> Vec<Value> {
        svc.read_stream(&stream_of(CONVERSATIONS_NS, id), None, 1000)
            .unwrap()
            .items
            .iter()
            .map(|e| serde_json::from_slice(&e.body).unwrap())
            .collect()
    }

    /// A conversation seeded straight into the store: its head and `messages`.
    fn seed(svc: &StateService, id: &str, head: &[u8], messages: &[Value]) {
        svc.store()
            .write(Durability::Normal, |w| -> Result<(), ServiceError> {
                let ops = Ops::new(w);
                ops.put(CONVERSATIONS_NS, id, CONVERSATION_STATE, head)?;
                for m in messages {
                    ops.append(
                        &stream_of(CONVERSATIONS_NS, id),
                        &serde_json::to_vec(m).unwrap(),
                    )?;
                }
                Ok(())
            })
            .unwrap();
    }

    /// Wait up to 5 s for `cond`.
    async fn eventually(what: &str, mut cond: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !cond() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[test]
    fn the_window_is_the_newest_whole_messages_that_fit() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::daemon::state::schema::V1).unwrap();
        let ms: Vec<Value> = (0..6)
            .map(|i| json!({"role": "user", "content": format!("{i}{}", "x".repeat(i * 10))}))
            .collect();
        let put = |seq: i64, body: &[u8]| {
            c.execute(
                "INSERT INTO entries (ns, stream, seq, body) VALUES ('agent/conversations', 'agent/conversations/w', ?1, ?2)",
                rusqlite::params![seq, body],
            )
            .unwrap();
        };
        for (i, m) in ms.iter().enumerate() {
            put(i as i64 + 1, &serde_json::to_vec(m).unwrap());
        }
        let window = |stream: &str, budget: usize| {
            let bytes = newest_messages(&c, stream, budget).unwrap();
            assert!(bytes.len() <= budget.max(2), "{} > {budget}", bytes.len());
            serde_json::from_slice::<Vec<Value>>(&bytes).unwrap()
        };
        // a budget that holds the newest three exactly, byte for byte, and one byte less
        let exact = serde_json::to_vec(&ms[3..]).unwrap();
        assert_eq!(
            newest_messages(&c, "agent/conversations/w", exact.len()).unwrap(),
            exact
        );
        assert_eq!(window("agent/conversations/w", exact.len() - 1), ms[4..]);
        assert_eq!(window("agent/conversations/w", 1 << 20), ms);
        assert_eq!(window("agent/conversations/w", 2), Vec::<Value>::new());
        assert_eq!(
            window("agent/conversations/none", 1 << 20),
            Vec::<Value>::new()
        );
        // a stored body that is not a message object is passed over, never sent
        put(7, b"not json");
        put(8, br#"{"role":"robot","content":"x"}"#);
        put(9, br#"["user"]"#);
        put(10, br#"{"role":"user","content":"x"} trailing"#);
        put(11, &serde_json::to_vec(&ms[0]).unwrap());
        let w = window("agent/conversations/w", 1 << 20);
        assert_eq!(w.len(), 7);
        assert_eq!(w[6], ms[0]);
    }

    /// A message another writer stored whole (J9 takes 1 MiB; the legacy import keeps a line
    /// whole, §2.5) fits no window: it is passed over, not a wall the window stops at.
    #[test]
    fn a_message_no_window_can_hold_is_passed_over() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let msg = |role: &str, content: String| json!({"role": role, "content": content});
        let old: Vec<Value> = (0..3).map(|i| msg("user", format!("old {i}"))).collect();
        // a legacy tool result of 700 KiB, then a little more conversation after it
        let big = msg("tool", "r".repeat(700 * 1024));
        let new: Vec<Value> = (0..2)
            .map(|i| msg("assistant", format!("new {i}")))
            .collect();
        let all: Vec<Value> = old.iter().chain([&big]).chain(&new).cloned().collect();
        seed(&svc, "legacy", HEAD_BODY, &all);
        assert!(serde_json::to_vec(&big).unwrap().len() > STORED_MESSAGE_MAX);
        let window = |budget: usize| {
            let stream = stream_of(CONVERSATIONS_NS, "legacy");
            let bytes = svc
                .store()
                .read(|c| newest_messages(c, &stream, budget))
                .unwrap();
            assert!(bytes.len() <= budget, "{} > {budget}", bytes.len());
            serde_json::from_slice::<Vec<Value>>(&bytes).unwrap()
        };
        let expect: Vec<Value> = old.iter().chain(&new).cloned().collect();
        assert_eq!(
            window(HISTORY_MAX),
            expect,
            "the messages around it, in order"
        );
        // a bound that holds it keeps it: `GET /chat/history` shows the whole conversation
        assert_eq!(window(HISTORY_READ_MAX), all);
        // nothing but messages no window holds: an empty window
        seed(&svc, "huge", HEAD_BODY, &[big.clone(), big]);
        let stream = stream_of(CONVERSATIONS_NS, "huge");
        let w = svc
            .store()
            .read(|c| newest_messages(c, &stream, HISTORY_MAX))
            .unwrap();
        assert_eq!(w, b"[]");
    }

    /// §2.3 rules 3 and 6: a member is cut, or a value replaced, and every other byte of the
    /// agent's body kept (its order, spacing, duplicate keys, numbers past `u64`).
    #[test]
    fn members_are_cut_and_set_byte_for_byte() {
        let cut = |text: &str| {
            cut_member(text.as_bytes(), "messages").map(|(body, values)| {
                let body = String::from_utf8(body).unwrap();
                serde_json::from_str::<serde::de::IgnoredAny>(&body).expect(&body);
                let values: Vec<String> = values
                    .iter()
                    .map(|v| String::from_utf8(v.to_vec()).unwrap())
                    .collect();
                (body, values)
            })
        };
        let pair = |body: &str, values: &[&str]| {
            Some((
                body.to_string(),
                values.iter().map(|v| v.to_string()).collect::<Vec<_>>(),
            ))
        };
        // in the middle, first, last, alone; spacing, order and the rest kept
        assert_eq!(
            cut(
                r#"{ "z": 1 ,"messages" : [1, 2] , "a":2.50E+2, "n":123456789012345678901234567890 }"#
            ),
            pair(
                r#"{ "z": 1 , "a":2.50E+2, "n":123456789012345678901234567890 }"#,
                &["[1, 2]"]
            )
        );
        assert_eq!(
            cut("{\n  \"messages\": [],\n  \"b\": \"x\",\n  \"a\": 2\n}"),
            pair("{\n  \"b\": \"x\",\n  \"a\": 2\n}", &["[]"])
        );
        assert_eq!(
            cut(r#"{"b":true,"messages":null}"#),
            pair(r#"{"b":true}"#, &["null"])
        );
        assert_eq!(cut(r#" { "messages":[{}] } "#), pair(" {  } ", &["[{}]"]));
        // every `messages` member, an escaped key's too; duplicates elsewhere kept
        assert_eq!(
            cut(r#"{"messages":1,"messages":2,"d":1,"d":2,"messages":3,"e":{"messages":4}}"#),
            pair(r#"{"d":1,"d":2,"e":{"messages":4}}"#, &["1", "2", "3"])
        );
        // no `messages` member, or not one object: nothing to cut
        assert_eq!(cut(r#"{"a":{"messages":[]}}"#), None);
        assert_eq!(cut(r#"[{"messages":[]}]"#), None);
        assert_eq!(cut(r#"{"messages":[]} {}"#), None);
        assert_eq!(cut("not json"), None);
        // a value replaced in place (every one), or added after the last member
        let set = |text: &str| {
            set_member(text.as_bytes(), "conversations", b"3")
                .map(|b| String::from_utf8(b).unwrap())
        };
        assert_eq!(
            set(r#"{"schema":1, "conversations": 7 ,"tasks_open":0,"conversations":8}"#).as_deref(),
            Some(r#"{"schema":1, "conversations": 3 ,"tasks_open":0,"conversations":3}"#)
        );
        assert_eq!(
            set("{\"b\":2.50 \n}").as_deref(),
            Some("{\"b\":2.50,\"conversations\":3 \n}")
        );
        assert_eq!(set(" { } ").as_deref(), Some(r#" {"conversations":3 } "#));
        assert_eq!(set("[1]"), None);
    }

    #[test]
    fn the_window_and_the_count_are_index_seeks() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(crate::daemon::state::schema::V1).unwrap();
        for sql in [NEWEST, CONVERSATIONS] {
            let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let params = vec!["x"; st.parameter_count()];
            let plan: Vec<String> = st
                .query_map(rusqlite::params_from_iter(params), |r| r.get(3))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert!(!plan.is_empty(), "{sql}");
            for step in &plan {
                assert!(step.starts_with("SEARCH "), "{sql}: {step}");
                assert!(!step.contains("TEMP B-TREE"), "{sql}: {step}");
            }
        }
    }

    #[test]
    fn a_turn_keeps_message_objects_and_stops_over_its_bound() {
        let mut t = TurnMessages::default();
        t.push(Some(json!({"role": "user", "content": "hi"})));
        t.push(Some(json!({"role": "robot"})));
        t.push(Some(json!("text")));
        t.push(None);
        t.push(Some(
            json!({"role": "tool", "content": "x".repeat(STORED_MESSAGE_MAX)}),
        ));
        assert_eq!(
            t.into_messages().unwrap(),
            vec![serde_json::to_vec(&json!({"role": "user", "content": "hi"})).unwrap()]
        );
        let mut t = TurnMessages::default();
        let big = json!({"role": "tool", "content": "x".repeat(STORED_MESSAGE_MAX - 40)});
        for _ in 0..(TURN_MAX / STORED_MESSAGE_MAX + 1) {
            t.push(Some(big.clone()));
        }
        assert!(
            t.into_messages().is_none(),
            "a turn over TURN_MAX is not saved"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_turn_is_appended_on_done_and_no_message_reaches_the_browser() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);

        let body = turn(&api, "c1", "hello there").await;
        // the browser's frames are today's: no `message` frame, `done` unchanged
        assert_eq!(
            body,
            "event: token\ndata: {\"text\":\"re: \"}\n\n\
             event: tool\ndata: {\"name\":\"kb.read\"}\n\n\
             event: done\ndata: {\"conversation_id\":\"c1\",\"reply\":\"re: hello there\",\"tool_trace\":[{\"name\":\"kb.read\",\"ok\":true}]}\n\n"
        );
        // a new conversation's `history` is `[]`, and the key is sent
        let sent = fake.chat_bodies();
        assert_eq!(
            sent[0],
            json!({"conversation_id": "c1", "message": "hello there", "stream": true, "history": []})
        );
        // the four messages the frames carried, in order, under a head
        let saved = stored(&svc, "c1");
        assert_eq!(saved.len(), 4);
        assert_eq!(saved[0], json!({"role": "user", "content": "hello there"}));
        assert_eq!(saved[2]["tool_call_id"], "c1");
        assert_eq!(
            saved[3],
            json!({"role": "assistant", "content": "re: hello there"})
        );
        let head = svc.get(CONVERSATIONS_NS, "c1").unwrap().unwrap();
        assert_eq!(
            (head.state.as_str(), head.body.as_slice()),
            (CONVERSATION_STATE, HEAD_BODY)
        );

        // the next turn reads them back as `history` and bumps the head's `seq`
        let body = turn(&api, "c1", "again").await;
        assert!(!body.contains("message"), "{body}");
        assert_eq!(
            fake.chat_bodies()[1]["history"],
            Value::Array(saved.clone())
        );
        let head2 = svc.get(CONVERSATIONS_NS, "c1").unwrap().unwrap();
        assert!(head2.seq > head.seq);
        let page = svc
            .read_stream(&stream_of(CONVERSATIONS_NS, "c1"), None, 1000)
            .unwrap();
        assert!(
            page.items[4..].iter().all(|e| e.seq > head2.seq),
            "the head first, one transaction"
        );
        assert_eq!(stored(&svc, "c1").len(), 6);

        // the history route answers from the store, the agent never asked
        let (status, h) = history_of(&api, "c1").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(h["schema"], 1);
        assert_eq!(h["conversation_id"], "c1");
        assert_eq!(h["messages"], Value::Array(stored(&svc, "c1")));
        assert!(!fake
            .paths()
            .iter()
            .any(|p| p.starts_with("/v1/chat/history")));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_non_streamed_answer_loses_messages_and_is_saved_the_same_way() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        let (status, body) =
            text(chat(State(Arc::clone(&api)), turn_body("c2", "hello you", false)).await).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"schema": 1, "conversation_id": "c2", "reply": "re: hello you",
                   "tool_trace": [{"name": "kb.read", "ok": true}]})
        );
        assert_eq!(fake.chat_bodies()[0]["history"], json!([]));
        let saved = stored(&svc, "c2");
        assert_eq!(saved.len(), 4);
        assert_eq!(saved[3]["content"], "re: hello you");
    }

    /// §2.3 rule 3, "the browser's frames and `done` are unchanged": a non-streamed answer
    /// reaches the browser as the agent wrote it, `messages` cut out and nothing else touched;
    /// one without `messages` passes as it is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_non_streamed_answer_keeps_the_agents_bytes() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        for word in ["raw", "bare"] {
            let message = format!("{word} bytes");
            let (status, body) =
                text(chat(State(Arc::clone(&api)), turn_body("c3", &message, false)).await).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body, raw_answer("c3", &format!("re: {message}"), None));
        }
        // the "raw" turn's two messages saved, the "bare" one carried none
        let saved = stored(&svc, "c3");
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0], json!({"role": "user", "content": "raw bytes"}));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn history_holds_at_most_512_kib_cut_at_a_message_boundary() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        // 120 messages of about 10 KiB: 1.2 MB, more than two windows
        let seeded: Vec<Value> = (0..120)
            .map(|i| {
                let role = if i % 2 == 0 { "user" } else { "assistant" };
                json!({"role": role, "content": format!("{i}:{}", "x".repeat(10_000 + i))})
            })
            .collect();
        seed(&svc, "long", HEAD_BODY, &seeded);
        turn(&api, "long", "next").await;
        let history = fake.chat_bodies()[0]["history"].as_array().unwrap().clone();
        let len = serde_json::to_vec(&history).unwrap().len();
        assert!(len <= HISTORY_MAX, "{len}");
        let k = history.len();
        assert!(k > 0 && k < seeded.len());
        assert_eq!(
            history,
            seeded[seeded.len() - k..],
            "the newest, whole, in order"
        );
        let one_more = serde_json::to_vec(&seeded[seeded.len() - k - 1..])
            .unwrap()
            .len();
        assert!(one_more > HISTORY_MAX, "cut at the boundary: {one_more}");
        // the turn itself was appended after them
        assert_eq!(stored(&svc, "long").len(), 122);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_browser_that_leaves_mid_turn_is_saved_at_done() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        let resp = chat(
            State(Arc::clone(&api)),
            turn_body("gone", "wait for me", true),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body().into_data_stream();
        let first = body.next().await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&first).contains("event: token"));
        drop(body); // the browser leaves mid-turn
        tokio::time::sleep(Duration::from_millis(100)).await;
        fake.open_gate();
        eventually("the turn to be saved", || stored(&svc, "gone").len() == 2).await;
        eventually("the agent to write its done", || fake.finished.load(SeqCst)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_non_streamed_turn_whose_browser_left_is_saved() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        let call = chat(
            State(Arc::clone(&api)),
            turn_body("gone2", "wait here", false),
        );
        assert!(tokio::time::timeout(Duration::from_millis(200), call)
            .await
            .is_err());
        fake.open_gate();
        eventually("the turn to be saved", || stored(&svc, "gone2").len() == 2).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_turn_saves_nothing() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        let body = turn(&api, "f", "boom now").await;
        assert!(body.ends_with(
            "event: error\ndata: {\"error\":\"model failed\",\"code\":\"upstream_error\"}\n\n"
        ));
        assert!(svc.get(CONVERSATIONS_NS, "f").unwrap().is_none());
        assert!(stored(&svc, "f").is_empty());
        // a turn over the agent's own bound is answered and not saved
        let body = turn(&api, "f", "huge turn").await;
        assert!(body.contains("event: done"), "{body}");
        assert!(stored(&svc, "f").is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_the_store_unavailable_a_turn_is_answered_not_saved_and_history_is_503() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), false);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        let body = turn(&api, "u", "hello anyone").await;
        assert!(body.contains("event: done"), "{body}");
        assert_eq!(
            fake.chat_bodies()[0]["history"],
            json!([]),
            "the key is always sent"
        );
        let (status, body) =
            text(chat(State(Arc::clone(&api)), turn_body("u", "plain", false)).await).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("messages"));
        assert!(!db_path(t.path()).exists(), "nothing written");
        let (status, p) = history_of(&api, "u").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(p["code"], "store_unavailable");
        assert!(
            p["detail"]
                .as_str()
                .unwrap()
                .contains("no identity is loaded"),
            "{p}"
        );
        // the status passes the agent's own count while the store is closed for the run
        let (status, s) = text(agent_status(State(Arc::clone(&api))).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<Value>(&s).unwrap()["conversations"],
            7
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn with_agent_full_a_turn_is_answered_and_not_saved() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        let before = vec![
            json!({"role": "user", "content": "q"}),
            json!({"role": "assistant", "content": "a"}),
        ];
        seed(&svc, "full", HEAD_BODY, &before);
        svc.set_full(Class::Agent, true);
        let body = turn(&api, "full", "hello full").await;
        assert!(body.contains("event: done"), "{body}");
        assert_eq!(
            fake.chat_bodies()[0]["history"],
            Value::Array(before.clone())
        );
        assert_eq!(stored(&svc, "full"), before, "answered and not saved");
        let (status, h) = history_of(&api, "full").await;
        assert_eq!(
            (status, h["messages"].clone()),
            (StatusCode::OK, Value::Array(before))
        );
        svc.set_full(Class::Agent, false);
        turn(&api, "full", "room again").await;
        assert_eq!(stored(&svc, "full").len(), 4);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_head_keeps_its_body_and_state_when_a_turn_bumps_it() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        let legacy = br#"{"legacy_lines":5,"schema":1}"#;
        seed(
            &svc,
            "old",
            legacy,
            &[json!({"role": "user", "content": "v0"})],
        );
        let before = svc.get(CONVERSATIONS_NS, "old").unwrap().unwrap();
        turn(&api, "old", "plain words").await;
        let after = svc.get(CONVERSATIONS_NS, "old").unwrap().unwrap();
        assert!(after.seq > before.seq);
        assert_eq!(
            (after.body.as_slice(), after.state.as_str()),
            (&legacy[..], CONVERSATION_STATE)
        );
        assert_eq!(stored(&svc, "old").len(), 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn history_answers_from_the_store_with_the_agent_down() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Stopped, &svc);
        // an unknown id on a store never written: 200, no messages, no file made
        let (status, h) = history_of(&api, "nobody").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            h,
            json!({"schema": 1, "conversation_id": "nobody", "messages": []})
        );
        assert!(!db_path(t.path()).exists());
        seed(
            &svc,
            "kept",
            HEAD_BODY,
            &[json!({"role": "user", "content": "still here"})],
        );
        let (status, h) = history_of(&api, "kept").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            h["messages"],
            json!([{"role": "user", "content": "still here"}])
        );
        for q in ["", "conversation_id=a.b", "conversation_id="] {
            let (status, body) =
                text(history(State(Arc::clone(&api)), RawQuery(Some(q.into()))).await).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{q}: {body}");
        }
        // chat itself still needs the agent
        let (status, _) =
            text(chat(State(Arc::clone(&api)), turn_body("kept", "hi", true)).await).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(fake.paths().is_empty(), "nothing was relayed");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_status_carries_the_stores_conversation_count() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        let status_json = |api: Arc<ApiState>| async move {
            let (status, body) = text(agent_status(State(api)).await).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            serde_json::from_str::<Value>(&body).unwrap()
        };
        // a store never written counts none, and a read creates no file
        let s = status_json(Arc::clone(&api)).await;
        assert_eq!(
            (s["conversations"].clone(), s["state"].clone()),
            (json!(0), json!("local"))
        );
        assert_eq!(s["kb"]["entries"], 3, "the rest is the agent's");
        assert!(!db_path(t.path()).exists());
        // byte for byte: only the count's digits differ from the agent's body
        let (_, raw) = text(agent_status(State(Arc::clone(&api))).await).await;
        assert_eq!(
            raw,
            r#"{"schema":1,"state":"local","kb":{"present":true,"entries":3},"conversations":0,"tasks_open":0}"#
        );
        for id in ["a", "b", "c"] {
            seed(
                &svc,
                id,
                HEAD_BODY,
                &[json!({"role": "user", "content": id})],
            );
        }
        assert_eq!(status_json(Arc::clone(&api)).await["conversations"], 3);
        turn(&api, "d", "plain").await;
        assert_eq!(status_json(Arc::clone(&api)).await["conversations"], 4);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_history_read_writes_nothing() {
        let fake = Fake::spawn();
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, _d) = node(&fake, ChildDisplay::Running, &svc);
        seed(
            &svc,
            "r",
            HEAD_BODY,
            &[json!({"role": "user", "content": "x"})],
        );
        // close the store (two idle passes): a clean close leaves no WAL
        svc.store().on_pass();
        svc.store().on_pass();
        assert!(!svc.store().is_open());
        let db = db_path(t.path());
        let wal = companion(&db, "-wal");
        let stamp = |p: &std::path::Path| {
            std::fs::metadata(p)
                .ok()
                .map(|m| (m.len(), m.modified().unwrap()))
        };
        let db0 = stamp(&db).expect("state.db");
        assert_eq!(stamp(&wal), None, "a clean close leaves no WAL");
        let (status, _) = history_of(&api, "r").await;
        assert_eq!(status, StatusCode::OK);
        let _ = text(agent_status(State(Arc::clone(&api))).await).await;
        assert!(svc.store().is_open());
        assert_eq!(stamp(&db), Some(db0), "nothing written while open");
        assert!(
            stamp(&wal).is_none_or(|(len, _)| len == 0),
            "nothing in the WAL"
        );
        svc.store().on_pass();
        svc.store().on_pass();
        assert_eq!(
            (stamp(&db), stamp(&wal)),
            (Some(db0), None),
            "nor at the close"
        );
    }

    /// §2.8, §19 "a chat turn": the WAL a turn writes, and a turn's history read on a short and a
    /// long conversation (run with `--ignored --nocapture`).
    #[test]
    #[ignore = "a measurement"]
    fn measure_a_turn() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let wal = companion(&db_path(t.path()), "-wal");
        let close = || {
            svc.store().on_pass();
            svc.store().on_pass();
        };
        let msg = |role: &str, n: usize| {
            serde_json::to_vec(&json!({"role": role, "content": "y".repeat(n)})).unwrap()
        };
        for (label, id) in [("first turn of a conversation", "m1"), ("next turn", "m1")] {
            // a store that holds something already: the first write creates the file
            seed(
                &svc,
                "warm",
                HEAD_BODY,
                &[json!({"role": "user", "content": "w"})],
            );
            close();
            let (ts, _h) = TurnStore::begin(Some(svc.clone()), id);
            ts.save(Some(vec![msg("user", 100), msg("assistant", 1000)]));
            drop(ts);
            let wal_bytes = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
            println!(
                "measure: {label} (user 100 B, reply 1,000 B): WAL {wal_bytes} B before the close"
            );
            close();
        }
        for total in [1usize << 20, 32 << 20] {
            let id = format!("len{total}");
            let n = total / 10_000;
            let batch: Vec<Value> = (0..n)
                .map(|i| json!({"role": "user", "content": format!("{i}{}", "z".repeat(10_000))}))
                .collect();
            for part in batch.chunks(90) {
                let stream = stream_of(CONVERSATIONS_NS, &id);
                svc.store()
                    .write(Durability::Normal, |w| -> Result<(), ServiceError> {
                        let ops = Ops::new(w);
                        ops.put(CONVERSATIONS_NS, &id, CONVERSATION_STATE, HEAD_BODY)?;
                        for m in part {
                            ops.append(&stream, &serde_json::to_vec(m).unwrap())?;
                        }
                        Ok(())
                    })
                    .unwrap();
            }
            close();
            let stream = stream_of(CONVERSATIONS_NS, &id);
            let start = std::time::Instant::now();
            let w = svc
                .store()
                .read(|c| newest_messages(c, &stream, HISTORY_MAX))
                .unwrap();
            let cold = start.elapsed();
            let start = std::time::Instant::now();
            let _ = svc
                .store()
                .read(|c| newest_messages(c, &stream, HISTORY_MAX))
                .unwrap();
            let warm = start.elapsed();
            println!(
                "measure: history window on a {total} B conversation: {} messages, {} B, open+read {cold:?}, read {warm:?}",
                serde_json::from_slice::<Vec<Value>>(&w).unwrap().len(),
                w.len(),
            );
            close();
        }
    }

    // ------------------------------------------------ Layer 8 §2.4 rule 2: the spool (row D6)

    /// A `111d` API over `svc` with no agent dialed: the events hook's tests drive it directly.
    fn spool_node(svc: &StateService) -> (Arc<ApiState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let layout = DaemonLayout {
            root: dir.path().to_path_buf(),
            etc: dir.path().join("etc"),
        };
        let mut dash = DashboardState::new("2026.12.13");
        dash.intelligence.agent = ChildDisplay::Running;
        let api = ApiState::new(Arc::new(RwLock::new(dash)), ApiConfig::new(layout, false));
        api.insert_ext(svc.clone());
        (api, dir)
    }

    /// The agent's spool write (§2.4 rule 1): a `.tmp-` file renamed into place.
    fn spool_file(root: &std::path::Path, dir: &str, id: &str, body: &Value) {
        let dir = root.join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join(format!(".tmp-{id}"));
        std::fs::write(&tmp, serde_json::to_vec(body).unwrap()).unwrap();
        std::fs::rename(&tmp, dir.join(format!("{id}.json"))).unwrap();
    }

    fn spool_proposal(root: &std::path::Path, id: &str, created_at: &str) {
        spool_file(
            root,
            spool::PROPOSALS_DIR,
            id,
            &json!({"schema": 1, "id": id, "node_id": null, "task_id": null, "kind": "chat",
                "title": format!("t {id}"), "body": "b", "created_at": created_at}),
        );
    }

    fn spool_task(root: &std::path::Path, id: &str, state: &str, proposal_id: Option<&str>) {
        spool_file(
            root,
            spool::TASKS_DIR,
            id,
            &json!({"schema": 1, "id": id, "kind": "diagnose", "refs": [], "note": null,
                "state": state, "proposal_id": proposal_id,
                "created_at": "2001-01-01T00:00:00Z", "finished_at": "2001-01-01T00:01:00Z"}),
        );
    }

    /// A proposal the hand-off met: undecided in the store and its file gone once proposals are
    /// handed over (`spool::HANDED_OVER`); until then its file, untouched.
    fn assert_met(svc: &StateService, root: &std::path::Path, id: &str) {
        let taken = spool::HANDED_OVER.contains(&spool::Kind::Proposal);
        let state = svc.get("agent/proposals", id).unwrap().map(|r| r.state);
        assert_eq!(state, taken.then(|| spool::UNDECIDED.to_string()), "{id}");
        let file = spool::Kind::Proposal.path(root, id);
        assert_eq!(file.exists(), !taken, "{id}");
    }

    fn published(api: &ApiState) -> Vec<(String, Value)> {
        api.events
            .subscribe(Some(api.events.base()))
            .replay
            .iter()
            .map(|f| (f.event.clone(), serde_json::from_str(&f.data).unwrap()))
            .collect()
    }

    /// One request to the proposals routes over `api`: its status and JSON body.
    async fn proposals_route(target: &Target, body: Option<Value>, path: &str) -> (u16, Value) {
        let until = Instant::now() + Duration::from_secs(5);
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let body = body.map(|b| b.to_string().into_bytes());
        let resp = http_async::send(target, method, path, body, Duration::from_secs(5), until)
            .await
            .unwrap();
        let status = resp.status.as_u16();
        let bytes = resp.read_to_end(1 << 20, until).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// The human's decision always finds its proposal: after its event and after a sweep (a
    /// subscription's; the daemon start's is the same call), the routes still list it, answer it and
    /// record the decision. A kind taken before its readers read the store fails here
    /// (`spool::HANDED_OVER`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_proposal_the_spool_met_is_still_the_humans_to_decide() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, dir) = spool_node(&svc);
        let now = OffsetDateTime::now_utc();
        let ts = now
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        spool_proposal(dir.path(), "prop-event", &ts);
        let frame = json!({"schema": 1, "seq": 1, "ts": ts, "kind": "proposal.written",
            "detail": {"proposal_id": "prop-event", "kind": "chat", "title": "t prop-event"}});
        on_agent_frame(
            &api,
            &frame.to_string(),
            &mut Dedupe::default(),
            &mut true,
            now,
        );
        spool_proposal(dir.path(), "prop-swept", &ts);
        spool::sweep_with(&svc, dir.path());

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = proposals::router().with_state(Arc::clone(&api));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let target = Target::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let (status, list) = proposals_route(&target, None, "/api/v1/proposals").await;
        assert_eq!(status, 200, "{list}");
        for id in ["prop-event", "prop-swept"] {
            let listed = list["proposals"].as_array().unwrap();
            assert!(listed.iter().any(|p| p["id"] == id), "{id}: {list}");
            let path = format!("/api/v1/proposals/{id}");
            let (status, one) = proposals_route(&target, None, &path).await;
            assert_eq!((status, &one["decision"]), (200, &Value::Null), "{id}");
            let path = format!("{path}/decision");
            let accept = json!({"decision": "accepted"});
            let (status, done) = proposals_route(&target, Some(accept.clone()), &path).await;
            assert_eq!(status, 200, "{id}: {done}");
            assert_eq!(done["decision"]["decision"], "accepted", "{id}");
            let (status, again) = proposals_route(&target, Some(accept), &path).await;
            assert_eq!(status, 409, "{id}: {again}");
        }
        server.abort();
    }

    /// G13 (4): the events hook hands the file an event names to the store, never gated on
    /// `is_fresh`: a frame from long before the subscriber started (a replay after a restart)
    /// raises no `proposal` frame and still hands its task and proposal over; a fresh
    /// `proposal.written` raises its frame.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_agent_event_hands_its_file_over_whatever_its_age() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, dir) = spool_node(&svc);
        let root = dir.path();
        spool_proposal(root, "prop-old", "2001-01-01T00:00:00Z");
        spool_task(root, "task-old", "done", Some("prop-old"));
        spool_task(root, "task-orphan", "failed", None);
        let now = OffsetDateTime::now_utc();
        let started = now;
        let mut dedupe = Dedupe::default();
        let mut first = true;
        let frame = |seq: u64, ts: &str, kind: &str, detail: Value| {
            json!({"schema": 1, "seq": seq, "ts": ts, "kind": kind, "detail": detail}).to_string()
        };
        on_agent_frame(
            &api,
            &frame(
                1,
                "2001-01-01T00:02:00Z",
                "task.done",
                json!({"task_id": "task-old", "kind": "diagnose", "proposal_id": "prop-old"}),
            ),
            &mut dedupe,
            &mut first,
            started,
        );
        on_agent_frame(
            &api,
            &frame(
                2,
                "2001-01-01T00:03:00Z",
                "task.orphaned",
                json!({"task_id": "task-orphan", "kind": "diagnose"}),
            ),
            &mut dedupe,
            &mut first,
            started,
        );
        assert!(
            published(&api).iter().all(|(e, _)| e == "agent"),
            "a replayed frame raises no proposal frame"
        );
        assert_eq!(
            svc.get(spool::TASKS_NS, "task-old").unwrap().unwrap().state,
            "done"
        );
        assert_eq!(
            svc.get(spool::TASKS_NS, "task-orphan")
                .unwrap()
                .unwrap()
                .state,
            "failed"
        );
        assert_met(&svc, root, "prop-old");

        let ts = now
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        spool_proposal(root, "prop-new", &ts);
        on_agent_frame(
            &api,
            &frame(
                3,
                &ts,
                "proposal.written",
                json!({"proposal_id": "prop-new", "kind": "chat", "title": "t prop-new"}),
            ),
            &mut dedupe,
            &mut first,
            started,
        );
        let frames = published(&api);
        let proposal_frames: Vec<&Value> = frames
            .iter()
            .filter(|(e, _)| e == "proposal")
            .map(|(_, d)| d)
            .collect();
        assert_eq!(proposal_frames.len(), 1, "{frames:?}");
        assert_eq!(proposal_frames[0]["id"], "prop-new");
        assert_met(&svc, root, "prop-new");
        assert_eq!(
            std::fs::read_dir(root.join(spool::TASKS_DIR))
                .unwrap()
                .count(),
            0
        );
    }

    /// G13 (4): every (re)subscription sweeps the spool once the stream head arrived: a file whose
    /// event was missed is ingested whatever its time, before the replay is read.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_subscription_sweeps_the_spool() {
        let t = tempfile::tempdir().unwrap();
        let svc = service(t.path(), true);
        let (api, dir) = spool_node(&svc);
        let root = dir.path();
        spool_proposal(root, "prop-missed", "2001-01-01T00:00:00Z");
        spool_task(root, "task-missed", "refused", None);
        spool_task(root, "task-running", "running", None);
        // one agent events connection: the stream head, nothing more, then the close
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if conn.read(&mut byte).unwrap_or(0) == 0 {
                    break;
                }
                head.push(byte[0]);
            }
            let _ = conn.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                  content-length: 0\r\nconnection: close\r\n\r\n",
            );
            String::from_utf8_lossy(&head).into_owned()
        });
        let target = Target::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let cfg = config(&api);
        let mut dedupe = Dedupe::default();
        let mut connected = false;
        let outcome = events_session(
            &api,
            &target,
            &cfg,
            &mut dedupe,
            OffsetDateTime::now_utc(),
            &mut connected,
        )
        .await;
        let head = server.join().unwrap();
        assert!(head.starts_with("GET /v1/agent/events "), "{head}");
        assert_eq!(outcome, Ok(()));
        assert!(connected);
        assert_met(&svc, root, "prop-missed");
        assert_eq!(
            svc.get(spool::TASKS_NS, "task-missed")
                .unwrap()
                .unwrap()
                .state,
            "refused"
        );
        assert_eq!(svc.get(spool::TASKS_NS, "task-running").unwrap(), None);
        let left: Vec<String> = std::fs::read_dir(root.join(spool::TASKS_DIR))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["task-running.json"]);
    }
}
