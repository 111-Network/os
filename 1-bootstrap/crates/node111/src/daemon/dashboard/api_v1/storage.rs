//! Layer 8's storage routes (`os/8-storage/README.md` §16.1, §16.2, §15.1, §4.5; row D14; rows D20,
//! D21 and D26 add theirs).
//!
//! - `GET /api/v1/storage`: `StorageStatus` ([`Storage::read`]) with the settings in force. A session
//!   or loopback; the agent's bearer reads. No secret and no consent hash is in it. Writes nothing.
//! - `PATCH /api/v1/storage/settings`: a human on loopback only (403 `loopback_only`; §15.1 "Who
//!   writes them"). The keys given, each checked by its setter, in one write; a refused key changes
//!   nothing. Any `origin` key is 400 until row D26, `keep_default` and `update_without_copy` always.
//! - `POST /api/v1/storage/export-offer`: a human. The class may then reclaim its oldest records;
//!   nothing is removed here.
//!
//! The agent's bearer is refused (401) on every non-GET by the global gate (`auth`).

use super::auth::LoopbackOnly;
use super::messages::{bad_request, handle};
use super::relay::store_unavailable;
use super::{ApiRouter, ApiState, Problem};
use crate::daemon::components::Components;
use crate::daemon::fabric::{self, json as fabric_json};
use crate::daemon::origin::is_sha256_hex;
use crate::daemon::state::service::{Class, ServiceError};
use crate::daemon::state::StateError;
use crate::daemon::storage::settings::{Owed, SettingsError, StorageSettings, Switch, UpdateError};
use crate::daemon::storage::Storage;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::Json;
use id111::keyset::NodeId;
use mesh111::fabric::FabricError;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

/// The Layer 8 storage routes of this file (§16.1).
pub fn router() -> ApiRouter {
    axum::Router::new()
        .route("/api/v1/storage", get(status))
        .route("/api/v1/storage/settings", patch(settings))
        .route("/api/v1/storage/export-offer", post(export_offer))
}

/// 503 `store_unavailable`, in the words of what is not open.
fn not_open(title: &str, detail: &str) -> Problem {
    Problem::new(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable", title).detail(detail)
}

/// The storage state. The dashboard answers before the stores are opened, and until then every route
/// here is a 503: figures of 0 would read as an empty node.
fn storage(api: &ApiState) -> Result<Arc<Storage>, Problem> {
    api.ext::<Arc<Storage>>().ok_or_else(|| {
        not_open(
            "The node's stores are not open yet.",
            "The node is still starting: ask again in a moment.",
        )
    })
}

fn no_message_store() -> Problem {
    not_open(
        "The message store is not open.",
        "Messaging is not running on this node; see the Messaging service page.",
    )
}

fn failed(title: &str, detail: impl Into<String>) -> Problem {
    Problem::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", title).detail(detail)
}

/// Runs `f`, which waits on the disk, off the runtime's workers; it runs to its end when the
/// request is dropped.
async fn off_runtime<T: Send + 'static>(
    title: &'static str,
    f: impl FnOnce() -> Result<T, Problem> + Send + 'static,
) -> Result<T, Problem> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(failed(title, e.to_string())))
}

// ---------------------------------------------------------------- GET /storage

async fn status(State(api): State<Arc<ApiState>>) -> Result<Response, Problem> {
    let storage = storage(&api)?;
    let components = api.ext::<Components>();
    let status = off_runtime("The storage figures could not be read.", move || {
        let declared = components.as_ref().map_or(&[][..], Components::declared);
        let mut status = storage.read(declared);
        status.settings = storage.settings().map(|(s, d)| settings_json(&s, d));
        Ok(status)
    });
    Ok(Json(status.await?).into_response())
}

/// `StorageSettings`: every setting a person may read (§15.1), no consent and no hash.
fn settings_json(s: &StorageSettings, keep_default: u64) -> Value {
    // no serving consent's text is owed before row D26, so every switch reads off
    let owed = Owed::default();
    let follow: Vec<String> = s.follow().iter().map(fabric_json::hex).collect();
    let sources: BTreeMap<String, Vec<String>> = s
        .sources()
        .into_iter()
        .map(|(publisher, urls)| (fabric_json::hex(&publisher), urls))
        .collect();
    json!({
        "keep_bytes": s.keep_bytes(),
        "keep_default": keep_default,
        "caps": { "agent": s.cap(Class::Agent), "heal": s.cap(Class::Heal) },
        "logs": { "max_file_bytes": s.log_max_file_bytes() },
        "follow": follow,
        "sources": sources,
        "origin": {
            "datasets": s.serves(Switch::Datasets, &owed),
            "components": s.serves(Switch::Components, &owed),
            "termux": s.serves(Switch::Termux, &owed),
            "max_streams": s.max_streams(),
        },
    })
}

// ---------------------------------------------------------------- PATCH /storage/settings

/// `StorageSettingsPatch`: the keys given. A cap's inner `None` is the contract's `null`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Patch {
    keep_bytes: Option<Option<u64>>,
    caps: [Option<Option<u64>>; 2],
    log_max_file_bytes: Option<u64>,
    follow: Option<Vec<NodeId>>,
    sources: Option<BTreeMap<NodeId, Vec<String>>>,
}

impl Patch {
    fn parse(body: &[u8]) -> Result<Patch, Problem> {
        let mut p = Patch::default();
        for (key, v) in object(body)? {
            match (key.as_str(), v) {
                ("keep_bytes", v) => p.keep_bytes = Some(bytes_or_null("keep_bytes", &v)?),
                ("caps", Value::Object(caps)) => {
                    for (class, v) in caps {
                        let Some(i) = Class::ALL.iter().position(|c| c.id() == class) else {
                            return Err(bad_request(format!(
                                "{class:?} has no cap of its own (agent, heal)."
                            )));
                        };
                        p.caps[i] = Some(bytes_or_null(&format!("caps.{class}"), &v)?);
                    }
                }
                ("logs", Value::Object(logs)) => {
                    for (key, v) in logs {
                        if key != "max_file_bytes" {
                            return Err(bad_request(format!(
                                "{key:?} is not a log setting (max_file_bytes)."
                            )));
                        }
                        p.log_max_file_bytes = Some(v.as_u64().ok_or_else(|| {
                            bad_request("logs.max_file_bytes must be a positive integer.")
                        })?);
                    }
                }
                ("follow", Value::Array(ids)) => {
                    let ids = ids.iter().map(|v| v.as_str().and_then(node_id));
                    p.follow = Some(ids.collect::<Option<_>>().ok_or_else(|| {
                        bad_request("follow must be a list of node ids of 64 lowercase hex.")
                    })?);
                }
                ("sources", Value::Object(sources)) => {
                    p.sources = Some(parse_sources(&sources).ok_or_else(|| {
                        bad_request(
                            "sources must map node ids of 64 lowercase hex to lists of URLs.",
                        )
                    })?);
                }
                ("origin", _) => {
                    return Err(bad_request(
                        "origin: serving datasets and components is not in this release.",
                    ))
                }
                // the round trip's hash; no key above asks for a consent
                ("accept_warning", Value::String(h)) if is_sha256_hex(&h) => {}
                (other, _) => {
                    return Err(bad_request(format!(
                        "{other:?} is not a writable storage setting (keep_bytes, caps, logs, follow, sources) or has the wrong type."
                    )))
                }
            }
        }
        Ok(p)
    }

    /// Every key given, in one change: the first refused one refuses them all.
    fn apply(&self, s: &mut StorageSettings) -> Result<(), SettingsError> {
        if let Some(keep) = self.keep_bytes {
            s.set_keep_bytes(keep)?;
        }
        for (class, cap) in Class::ALL.into_iter().zip(self.caps) {
            if let Some(cap) = cap {
                s.set_cap(class, cap)?;
            }
        }
        if let Some(max) = self.log_max_file_bytes {
            s.set_log_max_file_bytes(max)?;
        }
        if let Some(follow) = &self.follow {
            s.set_follow(follow)?;
        }
        if let Some(sources) = &self.sources {
            s.set_sources(sources)?;
        }
        Ok(())
    }
}

fn object(body: &[u8]) -> Result<Map<String, Value>, Problem> {
    match serde_json::from_slice(body) {
        Ok(Value::Object(o)) => Ok(o),
        _ => Err(bad_request("Body must be a JSON object.")),
    }
}

fn node_id(hex: &str) -> Option<NodeId> {
    fabric_json::parse_node_id(hex)
}

fn bytes_or_null(key: &str, v: &Value) -> Result<Option<u64>, Problem> {
    match v {
        Value::Null => Ok(None),
        v => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| bad_request(format!("{key} must be a non-negative integer or null."))),
    }
}

fn parse_sources(map: &Map<String, Value>) -> Option<BTreeMap<NodeId, Vec<String>>> {
    map.iter()
        .map(|(publisher, urls)| {
            let urls = urls.as_array()?.iter();
            let urls = urls.map(|u| u.as_str().map(str::to_string));
            Some((node_id(publisher)?, urls.collect::<Option<_>>()?))
        })
        .collect()
}

async fn settings(
    _lo: LoopbackOnly,
    State(api): State<Arc<ApiState>>,
    body: Bytes,
) -> Result<Response, Problem> {
    const FAILED: &str = "The storage settings could not be saved.";
    let patch = Patch::parse(&body)?;
    let storage = storage(&api)?;
    let after = off_runtime(FAILED, move || {
        storage.update(|s| patch.apply(s)).map_err(|e| match e {
            UpdateError::Change(e) => bad_request(e.to_string()),
            UpdateError::TooLarge => bad_request("The settings would be too large."),
            e => failed(FAILED, e.to_string()),
        })
    });
    let (settings, keep_default) = after.await?;
    Ok(Json(settings_json(&settings, keep_default)).into_response())
}

// ---------------------------------------------------------------- POST /storage/export-offer

/// The class of a `StorageExportOfferRequest`: `None` is `fabric`.
fn parse_offer(body: &[u8]) -> Result<Option<Class>, Problem> {
    let o = object(body)?;
    let class = o.get("class").and_then(Value::as_str);
    match class.filter(|_| o.len() == 1) {
        Some("fabric") => Ok(None),
        Some("agent") => Ok(Some(Class::Agent)),
        Some("heal") => Ok(Some(Class::Heal)),
        _ => Err(bad_request(
            "The body is {\"class\": \"fabric\" | \"agent\" | \"heal\"}.",
        )),
    }
}

async fn export_offer(
    State(api): State<Arc<ApiState>>,
    body: Bytes,
) -> Result<StatusCode, Problem> {
    const FAILED: &str = "The answer could not be saved.";
    let class = parse_offer(&body)?;
    let storage = storage(&api)?;
    match class {
        None => {
            let handle = handle(&api).map_err(|_| no_message_store())?;
            let fabric = handle.fabric().ok_or_else(no_message_store)?;
            let answered = storage.answer_fabric_offer(fabric).await;
            answered.map_err(|e| match e {
                FabricError::Stopped => no_message_store(),
                e => fabric::problem(&e),
            })?;
        }
        Some(class) => {
            off_runtime(FAILED, move || {
                storage.answer_offer(class).map_err(|e| match e {
                    ServiceError::State(StateError::Unavailable(r)) => {
                        store_unavailable(r.to_string())
                    }
                    e => failed(FAILED, e.to_string()),
                })
            })
            .await?;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}
