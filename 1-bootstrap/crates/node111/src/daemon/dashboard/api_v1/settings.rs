//! `GET/PATCH /api/v1/settings` — `<root>/state/settings.json`
//! `{schema:1, alias, lan_enabled, offer}` (spec §6.7, §10). Owned by Layer 4
//! task R2.
//!
//! - `PATCH` is a partial merge of `SettingsPatch`; the whole patch is
//!   validated first and applied atomically (all or nothing). `schema` in a
//!   patch is ignored; any other unknown key is `400 bad_request` (typos must
//!   not silently succeed).
//! - `alias`: string ≤ 64 chars after trimming, no control characters; empty or
//!   `null` clears it.
//! - `lan_enabled` and `offer` are loopback-only, checked per field: a patch
//!   that carries either from a non-loopback peer is `403 loopback_only` and
//!   nothing is written.
//! - `lan_enabled` is the single source of truth for LAN sharing (`111 config
//!   dashboard.lan` writes the same file); it takes effect on daemon restart.
//!   When the env file (`<etc>/env`) carries `DASHBOARD_LAN`, that value wins
//!   and the setting is locked: `lan_locked: true`, and a patch that sets
//!   `lan_enabled` is `409 settings_locked` (nothing written) whose detail names
//!   the env file.
//! - `offer: accepted|dismissed` is also written to `state/offer.json` in the
//!   exact format `111 config offer` writes, and mirrored into `/status.offer`,
//!   so Layer 1 stays consistent.
//! - Reads: `alias` from the file; `lan_enabled` is the *configured* value the
//!   next daemon start will use (`bind::lan_config`: the env override when
//!   present, else the file) and `lan_locked` says whether the env pins it;
//!   `offer` from `state/offer.json` (Layer 1's record), else the file's last
//!   write.
//! - A PATCH that cannot be written is `500 internal`: nothing changed, or its
//!   detail names what holds.
//! - Every successful PATCH publishes a `status` frame (alias shows in status).

use super::{auth, status, ApiRouter, ApiState, Problem};
use crate::daemon::dashboard::bind::{self, SETTINGS_FILE};
use crate::daemon::dashboard::OfferState;
use crate::util::fs;
use anyhow::Context;
use axum::extract::State;
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Alias length cap (characters, after trimming).
pub const ALIAS_MAX: usize = 64;
pub const OFFER_FILE: &str = "offer.json";
/// Opens the detail of a failed `PATCH` that left both files as they were.
const UNCHANGED: &str = "Nothing changed";

pub fn router() -> ApiRouter {
    axum::Router::new().route("/api/v1/settings", get(get_settings).patch(patch_settings))
}

/// `state/settings.json` on disk (missing keys default; garbled file = defaults).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsFile {
    #[serde(default = "schema_one")]
    pub schema: u32,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub lan_enabled: bool,
    #[serde(default)]
    pub offer: Option<String>,
}

fn schema_one() -> u32 {
    1
}

impl Default for SettingsFile {
    fn default() -> Self {
        SettingsFile {
            schema: 1,
            alias: None,
            lan_enabled: false,
            offer: None,
        }
    }
}

/// The `Settings` response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub schema: u32,
    pub alias: Option<String>,
    pub lan_enabled: bool,
    /// `DASHBOARD_LAN` in the env file overrides `lan_enabled` (UI disables the toggle).
    pub lan_locked: bool,
    pub offer: Option<String>,
}

/// Read `state/settings.json` (absent/garbled → defaults).
pub fn read_file(state_dir: &Path) -> SettingsFile {
    // `sudo 111 config` reads it too
    fs::read_regular(&state_dir.join(SETTINGS_FILE), fs::SMALL_FILE_MAX)
        .ok()
        .and_then(|(b, _)| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Configured LAN sharing (env override, else settings) as the next daemon
/// start will see it, plus whether the env file locks it.
pub fn lan_config(api: &ApiState) -> bind::LanConfig {
    let env = crate::daemon::load_env(&api.layout.etc).unwrap_or_default();
    bind::lan_config(&env, &api.layout.state_dir())
}

/// Configured LAN sharing (see [`lan_config`]).
pub fn lan_configured(api: &ApiState) -> bool {
    lan_config(api).enabled
}

/// `409 settings_locked`: `DASHBOARD_LAN` in `env_file` pins LAN sharing.
pub fn locked_problem(env_file: &Path) -> Problem {
    Problem::new(
        StatusCode::CONFLICT,
        "settings_locked",
        "LAN sharing is pinned",
    )
    .detail(format!(
        "{} in {} sets LAN sharing and overrides this setting. Remove that line \
         (`sudo 111 config dashboard.lan true|false` does it), then restart the node.",
        bind::LAN_ENV_KEY,
        env_file.display()
    ))
}

fn valid_offer_state(s: &str) -> bool {
    matches!(s, "offered" | "accepted" | "dismissed")
}

/// `state/offer.json` `state` (Layer 1's offer record).
pub fn read_offer_state(state_dir: &Path) -> Option<String> {
    let v: Value = serde_json::from_slice(&std::fs::read(state_dir.join(OFFER_FILE)).ok()?).ok()?;
    v["state"]
        .as_str()
        .filter(|s| valid_offer_state(s))
        .map(str::to_owned)
}

/// Current settings (GET body and PATCH response).
pub fn current(api: &ApiState) -> Settings {
    let state_dir = api.layout.state_dir();
    let f = read_file(&state_dir);
    let offer = read_offer_state(&state_dir).or(f.offer.filter(|s| valid_offer_state(s)));
    let lan = lan_config(api);
    Settings {
        schema: 1,
        alias: f.alias,
        lan_enabled: lan.enabled,
        lan_locked: lan.locked,
        offer,
    }
}

async fn get_settings(State(api): State<Arc<ApiState>>) -> Json<Settings> {
    Json(current(&api))
}

/// A validated patch.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Patch {
    /// `Some(None)` clears the alias.
    pub alias: Option<Option<String>>,
    pub lan_enabled: Option<bool>,
    pub offer: Option<&'static str>,
}

impl Patch {
    /// Does this patch touch a loopback-only field?
    pub fn needs_loopback(&self) -> bool {
        self.lan_enabled.is_some() || self.offer.is_some()
    }
}

fn bad(detail: impl Into<String>) -> Problem {
    Problem::new(
        StatusCode::BAD_REQUEST,
        "bad_request",
        "invalid settings patch",
    )
    .detail(detail)
}

/// Validate a `SettingsPatch` body.
pub fn parse_patch(body: &[u8]) -> Result<Patch, Problem> {
    let v: Value = serde_json::from_slice(body).map_err(|_| bad("body must be a JSON object"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| bad("body must be a JSON object"))?;
    let mut p = Patch::default();
    for (k, val) in obj {
        match k.as_str() {
            "alias" => {
                p.alias = Some(match val {
                    Value::Null => None,
                    Value::String(s) => {
                        let t = s.trim();
                        if t.chars().count() > ALIAS_MAX {
                            return Err(bad(format!(
                                "alias is longer than {ALIAS_MAX} characters"
                            )));
                        }
                        if t.chars().any(char::is_control) {
                            return Err(bad("alias contains control characters"));
                        }
                        (!t.is_empty()).then(|| t.to_string())
                    }
                    _ => return Err(bad("alias must be a string or null")),
                })
            }
            "lan_enabled" => {
                p.lan_enabled = Some(
                    val.as_bool()
                        .ok_or_else(|| bad("lan_enabled must be a boolean"))?,
                )
            }
            "offer" => {
                p.offer = Some(match val.as_str() {
                    Some("accepted") => "accepted",
                    Some("dismissed") => "dismissed",
                    _ => return Err(bad("offer must be \"accepted\" or \"dismissed\"")),
                })
            }
            "schema" => {}
            other => return Err(bad(format!("unknown setting {other:?}"))),
        }
    }
    Ok(p)
}

/// Serializes read-merge-write of the settings + offer files.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

fn rfc3339_now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".into())
}

/// `state/offer.json` exactly as `111 config offer accept|dismiss` writes it.
pub fn write_offer(state_dir: &Path, state: &str) -> anyhow::Result<()> {
    let body = serde_json::json!({
        "schema": 1,
        "tier": "standard",
        "state": state,
        "recorded_at": rfc3339_now(),
    });
    fs::atomic_write(
        &state_dir.join(OFFER_FILE),
        body.to_string().as_bytes(),
        0o644,
    )
}

/// Apply a validated patch to disk (+ the in-memory offer mirror). When the
/// second file cannot be written the first is put back; the error says what
/// holds.
pub fn apply(api: &ApiState, p: &Patch) -> anyhow::Result<()> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let state_dir = api.layout.state_dir();
    std::fs::create_dir_all(&state_dir).context(UNCHANGED)?;
    let mut f = read_file(&state_dir);
    f.schema = 1;
    if let Some(alias) = &p.alias {
        f.alias = alias.clone();
    }
    if let Some(lan) = p.lan_enabled {
        f.lan_enabled = lan;
    }
    if let Some(offer) = p.offer {
        f.offer = Some(offer.to_string());
    }
    let json = serde_json::to_vec_pretty(&f)?;
    let path = state_dir.join(SETTINGS_FILE);
    let held = fs::read_regular(&path, fs::SMALL_FILE_MAX).ok();
    fs::atomic_write(&path, &json, 0o644).context(UNCHANGED)?;
    if let Some(offer) = p.offer {
        if let Err(e) = write_offer(&state_dir, offer) {
            let undone = match held {
                Some((bytes, _)) => fs::atomic_write(&path, &bytes, 0o644),
                None => std::fs::remove_file(&path)
                    .map_err(Into::into)
                    .and_then(|()| fs::fsync_dir(&state_dir)),
            };
            return Err(match undone {
                Ok(()) => e.context(UNCHANGED),
                Err(undo) => e.context(format!(
                    "{SETTINGS_FILE} holds the change and {OFFER_FILE} does not ({undo:#})"
                )),
            });
        }
        api.dash.write().unwrap().offer = Some(OfferState {
            tier: "standard".into(),
            state: offer.into(),
        });
    }
    Ok(())
}

async fn patch_settings(
    State(api): State<Arc<ApiState>>,
    ext: Extensions,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let patch = match parse_patch(&body) {
        Ok(p) => p,
        Err(problem) => return problem.into_response(),
    };
    if patch.needs_loopback() && !auth::on_node(&headers, &ext) {
        return auth::loopback_only().into_response();
    }
    if patch.lan_enabled.is_some() && lan_config(&api).locked {
        return locked_problem(&api.layout.etc.join("env")).into_response();
    }
    if let Err(e) = apply(&api, &patch) {
        eprintln!("111 daemon: settings write failed: {e:#}");
        return Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "could not save settings",
        )
        .detail(format!("{e:#}"))
        .into_response();
    }
    status::publish_now(&api);
    Json(current(&api)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_validation() {
        assert_eq!(parse_patch(b"{}").unwrap(), Patch::default());
        let p = parse_patch(br#"{"alias":"  kitchen node  ","schema":1}"#).unwrap();
        assert_eq!(p.alias, Some(Some("kitchen node".into())));
        assert!(!p.needs_loopback());
        assert_eq!(
            parse_patch(br#"{"alias":"   "}"#).unwrap().alias,
            Some(None)
        );
        assert_eq!(parse_patch(br#"{"alias":null}"#).unwrap().alias, Some(None));
        let ok64 = format!(r#"{{"alias":"{}"}}"#, "é".repeat(64));
        assert!(parse_patch(ok64.as_bytes()).is_ok());
        let long = format!(r#"{{"alias":"{}"}}"#, "a".repeat(65));
        assert_eq!(
            parse_patch(long.as_bytes()).unwrap_err().code,
            "bad_request"
        );
        for bad_body in [
            &br#"{"alias":5}"#[..],
            br#"{"alias":"a\u0007b"}"#,
            br#"{"lan_enabled":"yes"}"#,
            br#"{"offer":"offered"}"#,
            br#"{"alais":"x"}"#,
            br#"[1]"#,
            b"not json",
        ] {
            assert!(
                parse_patch(bad_body).is_err(),
                "{}",
                String::from_utf8_lossy(bad_body)
            );
        }
        let p = parse_patch(br#"{"lan_enabled":true,"offer":"dismissed"}"#).unwrap();
        assert!(p.needs_loopback());
        assert_eq!(p.offer, Some("dismissed"));
    }

    #[test]
    fn settings_file_defaults_and_garbage() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_file(dir.path()), SettingsFile::default());
        std::fs::write(dir.path().join(SETTINGS_FILE), "garbage").unwrap();
        assert_eq!(read_file(dir.path()), SettingsFile::default());
        std::fs::write(dir.path().join(SETTINGS_FILE), r#"{"alias":"x"}"#).unwrap();
        assert_eq!(read_file(dir.path()).alias.as_deref(), Some("x"));
        assert_eq!(read_file(dir.path()).schema, 1);
    }
}
