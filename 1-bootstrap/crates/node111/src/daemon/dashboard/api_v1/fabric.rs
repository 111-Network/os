//! `/api/v1/fabric*` (`os/5-messaging/README.md` §7.3, §9, §15; contract
//! `getFabric`, `enrollHub`, `offerHub`, `dismissHubOffer`,
//! `patchFabricSettings`).
//!
//! - `GET /fabric` → `FabricStatus` (links, home hub, custody, store,
//!   settings incl. per-class quotas). While the fabric is not running the
//!   same shape answers with `store.open: false`.
//! - `POST /fabric/hub/enroll {address, code, card?}` (member side): `409`
//!   while this node already has a home hub (one per node in v1); waits for
//!   `ENROLL_OK` up to the configured bound (the fabric has no timers — the
//!   route bounds the wait); unreachable or refused ⇒ `502 upstream_error`,
//!   the hub's lockout ⇒ `429 rate_limited`; `200 FabricHub` on success.
//!   `address` is the contract's `host:port`: an IP literal (`ip:port`,
//!   `[v6]:port`) is used as is; a host name (the Settings page and the CLI
//!   accept one) is resolved once, here, bounded by [`RESOLVE_TIMEOUT`],
//!   and its first IPv4 answer (else the first answer) is dialed and
//!   persisted (a name that does not resolve ⇒ `502 upstream_error`). The
//!   home hub is then kept by address, not by name (v1). An address that
//!   names no peer — unspecified (`0.0.0.0`, `::`: a connect reaches this
//!   node itself), multicast, broadcast, or loopback while the adapter
//!   refuses loopback peers (§2) — is `400` with the `host:port` hint, as a
//!   literal and as a resolved name alike (`settings::dial_refusal`).
//!   Enrollment success persists `home_hub` to `fabric/settings` before the
//!   `200` (the `Settings` event writes it again).
//!   An attempt that ends without `ENROLL_OK` leaves nothing behind (§7.3;
//!   mesh111 `Fabric::enroll`): on a refusal (`502`/`429`) and on a wait
//!   that times out (`502`, the wait is dropped and the fabric abandons the
//!   attempt) the dial it started is released — unless the home hub or a
//!   configured `peers` entry holds that address — and a hub card pinned
//!   only for it is forgotten (a contact that existed before is kept). A
//!   late `ENROLL_OK` is then ignored; enroll again with a fresh code.
//! - `POST /fabric/hub/offer` → `HubOffer` (`Cache-Control: no-store`; the
//!   code is shown once) — loopback-only (`403 loopback_only`); `409
//!   bad_request` when this node holds no custody (turn on the hub role
//!   first), `409 restore_pending` while it has no card to put in the bundle.
//!   Layer 7 §7.5 (row D9): while this hub is a gateway (the carrier on and
//!   the hub role held, `FabricHandle::gateway_offer`) the offer carries the
//!   additive `gateway {carrier, mode}`; otherwise the key is absent and the
//!   offer is as before. The `111HUB:` text bundle is unchanged, so the fact
//!   reaches the offer screen only: a member that scans the QR learns
//!   nothing of it (INTRO and cards carry nothing new either).
//! - `DELETE /fabric/hub/offer` → `204` (idempotent) — loopback-only.
//! - `PATCH /fabric/settings` → `FabricSettings` — loopback-only; unknown
//!   keys, unknown quota classes and wrong types are `400`. The listener is
//!   reconciled before the answer (`listen_lan` takes effect immediately).
//!   `500 internal` when `fabric/settings` could not be written: no switch
//!   changed then, in this run either; quotas in the same body are saved
//!   (they are the store's).
//!
//! The agent's bearer reads `GET /fabric` (§17 `fabric.read`) and nothing
//! else here: enroll, offer, dismiss and settings are `401` for it.

use super::auth::LoopbackOnly;
use super::messages::{bad_request, handle};
use super::{ApiRouter, ApiState, Problem};
use crate::daemon::fabric::{
    self, json, settings::dial_refusal, FabricHandle, GatewayOffer, SyncError,
};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::Json;
use mesh111::fabric::{FabricError, SettingsPatch};
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub fn router() -> ApiRouter {
    axum::Router::new()
        .route("/api/v1/fabric", get(status))
        .route("/api/v1/fabric/hub/enroll", post(enroll))
        .route("/api/v1/fabric/hub/offer", post(offer).delete(dismiss))
        .route("/api/v1/fabric/settings", patch(settings))
}

async fn status(State(api): State<Arc<ApiState>>) -> Response {
    let Some(h) = api.ext::<Arc<FabricHandle>>() else {
        return fabric::starting().into_response();
    };
    match h.status_json().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => fabric::problem(&e).into_response(),
    }
}

/// How long a host name in `address` may take to resolve.
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest host name accepted (RFC 1035).
const HOST_MAX: usize = 253;

/// The hub address of an enrollment request (contract `host:port`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum HubAddr {
    /// An IP literal with its port.
    Ip(SocketAddr),
    /// A host name and port, resolved by the route.
    Name(String, u16),
}

impl std::fmt::Display for HubAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HubAddr::Ip(a) => write!(f, "{a}"),
            HubAddr::Name(h, p) => write!(f, "{h}:{p}"),
        }
    }
}

/// `host:port`: an IP literal that names a peer (not unspecified,
/// multicast or broadcast — [`dial_refusal`]; loopback is judged by the
/// route, which knows the adapter's rule), or a DNS-style name (letters,
/// digits, `-` and `.`, starting and ending with a letter or digit, ≤ 253, a
/// last label that is not all digits) and a port 1–65535. Anything else (a
/// scheme, a path, a bare host, a malformed IP) is `None`.
fn parse_hub_addr(raw: &str) -> Option<HubAddr> {
    let t = raw.trim();
    if let Ok(a) = t.parse::<SocketAddr>() {
        return dial_refusal(&a, false).is_none().then_some(HubAddr::Ip(a));
    }
    let (host, port) = t.rsplit_once(':')?;
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0 && port.bytes().all(|b| b.is_ascii_digit()))?;
    let edge = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
    let ok = !host.is_empty()
        && host.len() <= HOST_MAX
        && edge(host.as_bytes().first())
        && edge(host.as_bytes().last())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        && !host.contains("..")
        // RFC 3696 §2: a top-level label is never all-numeric — and a
        // numeric-looking host (`1.2.3`) would reach `inet_aton`'s legacy
        // forms in the resolver.
        && host
            .rsplit('.')
            .next()
            .is_some_and(|l| l.bytes().any(|b| b.is_ascii_alphabetic()));
    ok.then(|| HubAddr::Name(host.to_ascii_lowercase(), port))
}

/// The socket address to dial for `a` (a name: resolved within
/// [`RESOLVE_TIMEOUT`]; the first IPv4 answer is preferred — a hub's
/// listener binds `0.0.0.0:11183` in v1 — else the resolver's first).
async fn resolve(a: &HubAddr) -> Result<SocketAddr, Problem> {
    let (host, port) = match a {
        HubAddr::Ip(s) => return Ok(*s),
        HubAddr::Name(h, p) => (h.clone(), *p),
    };
    let unreachable = |why: String| {
        Problem::new(
            StatusCode::BAD_GATEWAY,
            "upstream_error",
            "The hub's name did not resolve.",
        )
        .detail(why)
    };
    let answer = tokio::time::timeout(
        RESOLVE_TIMEOUT,
        tokio::net::lookup_host((host.as_str(), port)),
    )
    .await;
    match answer {
        Ok(Ok(addrs)) => {
            let all: Vec<SocketAddr> = addrs.collect();
            all.iter()
                .find(|a| a.is_ipv4())
                .or_else(|| all.first())
                .copied()
                .ok_or_else(|| {
                    unreachable(format!(
                        "{host} has no address; type the hub's IP address instead."
                    ))
                })
        }
        Ok(Err(e)) => Err(unreachable(format!(
            "{host}: {e}; type the hub's IP address instead."
        ))),
        Err(_) => Err(unreachable(format!(
            "{host} did not resolve within {} s; type the hub's IP address instead.",
            RESOLVE_TIMEOUT.as_secs()
        ))),
    }
}

/// The `400` detail for an address that is not the hub's `host:port`.
const ADDRESS_HINT: &str = "address must be the hub's host:port, like 192.168.1.20:11183 (no scheme, no path; not 0.0.0.0, multicast or broadcast).";

struct EnrollReq {
    address: HubAddr,
    code: String,
    card: Option<String>,
}

fn parse_enroll(body: &[u8]) -> Result<EnrollReq, Problem> {
    let shape = "Body must be {\"address\": \"host:port\", \"code\": <8 characters>, \"card\"?: <the hub's card>}.";
    let obj = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(o)) => o,
        _ => return Err(bad_request(shape)),
    };
    let mut address = None;
    let mut code = None;
    let mut card = None;
    for (k, v) in obj {
        match (k.as_str(), v) {
            ("address", Value::String(s)) => address = Some(s),
            ("code", Value::String(s)) => code = Some(s),
            ("card", Value::String(s)) => card = Some(s),
            _ => return Err(bad_request(shape)),
        }
    }
    let (Some(address), Some(code)) = (address, code) else {
        return Err(bad_request(shape));
    };
    let address = parse_hub_addr(&address).ok_or_else(|| bad_request(ADDRESS_HINT))?;
    Ok(EnrollReq {
        address,
        code,
        card: card.filter(|c| !c.trim().is_empty()),
    })
}

async fn enroll(State(api): State<Arc<ApiState>>, body: Bytes) -> Response {
    let req = match parse_enroll(&body) {
        Ok(r) => r,
        Err(p) => return p.into_response(),
    };
    let h = match handle(&api) {
        Ok(h) => h,
        Err(p) => return p.into_response(),
    };
    let Some(f) = h.fabric() else {
        return fabric::not_running().into_response();
    };
    match f.settings().await {
        Ok(s) if s.home_hub.is_some() => {
            return Problem::new(
                StatusCode::CONFLICT,
                "bad_request",
                "This node already has a home hub.",
            )
            .detail("A node has one home hub in v1; forget the current hub's contact first.")
            .into_response()
        }
        Ok(_) => {}
        Err(e) => return fabric::problem(&e).into_response(),
    }
    let address = match resolve(&req.address).await {
        Ok(a) => a,
        Err(p) => return p.into_response(),
    };
    // a name may resolve to what a literal may not be; loopback per the
    // adapter's rule (§2: never a peer in production)
    if let Some(why) = dial_refusal(&address, h.refuse_loopback()) {
        return bad_request(format!(
            "{} ({address}): {why}. {ADDRESS_HINT}",
            req.address
        ))
        .into_response();
    }
    let wait = h.enroll_timeout();
    let r = tokio::time::timeout(wait, f.enroll(address, &req.code, req.card.as_deref())).await;
    match r {
        Ok(Ok(())) => {
            // home_hub on disk before the member says it is enrolled (the
            // Settings event is the second writer)
            match h.sync_settings().await {
                Ok(_) => {}
                Err(SyncError::NotSaved(e)) => {
                    h.refresh_facts().await;
                    return not_saved(
                        "The enrollment could not be saved.",
                        format!(
                            "This node is enrolled with the hub in this run, but a restart would \
                             forget it. Free disk space; the next settings change that is saved \
                             keeps it. ({e})"
                        ),
                    )
                    .into_response();
                }
                Err(e) => eprintln!("111 fabric: settings after enrollment: {e}"),
            }
            match f.status().await {
                Ok(st) => {
                    h.refresh_facts().await;
                    Json(json::hub(&st.hub)).into_response()
                }
                Err(e) => fabric::problem(&e).into_response(),
            }
        }
        Ok(Err(e)) => fabric::problem(&e).into_response(),
        Err(_) => Problem::new(
            StatusCode::BAD_GATEWAY,
            "upstream_error",
            "The hub did not answer.",
        )
        .detail(format!(
            "No enrollment answer from {} within {} s; check the address and that the hub is on.",
            req.address,
            wait.as_secs()
        ))
        .into_response(),
    }
}

async fn offer(_lo: LoopbackOnly, State(api): State<Arc<ApiState>>) -> Response {
    let h = match handle(&api) {
        Ok(h) => h,
        Err(p) => return p.into_response(),
    };
    let Some(f) = h.fabric() else {
        return fabric::not_running().into_response();
    };
    if h.own_announce().is_empty() {
        // §4: no announce yet ⇒ no card for the bundle; a member could not
        // seal its ENROLL to this hub.
        return Problem::new(
            StatusCode::CONFLICT,
            "restore_pending",
            "This node has no card yet, so it cannot offer.",
        )
        .detail("Nothing is announced until the identity restore completes (§4).")
        .into_response();
    }
    let addresses = h.offer_addresses().await;
    let address = addresses.first().map(|a| a.address);
    let mut view = match f.offer(address).await {
        Ok(v) => v,
        Err(FabricError::Invalid(_)) => return Problem::new(
            StatusCode::CONFLICT,
            "bad_request",
            "This node is not a hub.",
        )
        .detail(
            "It holds no mail for other nodes: turn on \"Let other nodes use this one as their \
                 home hub\" (or custody opt-in) first, then offer again.",
        )
        .into_response(),
        Err(e) => return fabric::problem(&e).into_response(),
    };
    with_current_card(&mut view, &h.own_announce());
    match json::offer(&view) {
        Ok(mut v) => {
            v["addresses"] = json::offer_addresses(&addresses);
            with_gateway(&mut v, h.gateway_offer());
            let mut resp = Json(v).into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp
        }
        Err(e) => Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "The offer could not be drawn.",
        )
        .detail(e)
        .into_response(),
    }
}

/// Put the current own card into an offer (§7.3 A8). The fabric's copy is
/// the announce read at its start; a settings change since (the hub role or
/// custody turned on) re-minted it, and the bundle a member scans must carry
/// the re-minted card (its roles say "hub"). A bundle that does not parse is
/// left as the fabric drew it.
fn with_current_card(view: &mut mesh111::fabric::OfferView, announce: &[u8]) {
    use mesh111::contacts::{card_text, HubBundle};
    if announce.is_empty() {
        return;
    }
    let card = card_text(announce);
    if view.card == card {
        return;
    }
    match view.bundle.as_deref().map(HubBundle::parse) {
        Some(None) => return,
        Some(Some(b)) => {
            view.bundle = Some(
                HubBundle {
                    card: card.clone(),
                    ..b
                }
                .text(),
            );
        }
        None => {}
    }
    view.card = card;
}

/// Add the offer's `gateway {carrier, mode}` (Layer 7 §7.5; contract
/// `HubOffer.gateway`, `GatewayOffer`) while this hub is a gateway; with no
/// gateway the key stays absent (the pre-Layer 7 offer, byte for byte). The
/// `bundle` text is never touched.
fn with_gateway(offer: &mut Value, gateway: Option<GatewayOffer>) {
    if let (Some(g), Some(o)) = (gateway, offer.as_object_mut()) {
        o.insert("gateway".into(), g.json());
    }
}

async fn dismiss(_lo: LoopbackOnly, State(api): State<Arc<ApiState>>) -> Response {
    let h = match handle(&api) {
        Ok(h) => h,
        Err(p) => return p.into_response(),
    };
    let Some(f) = h.fabric() else {
        return fabric::not_running().into_response();
    };
    match f.dismiss_offer().await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => fabric::problem(&e).into_response(),
    }
}

/// `500 internal`: `fabric/settings` was not written.
fn not_saved(title: &str, detail: String) -> Problem {
    Problem::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", title).detail(detail)
}

/// `FabricSettingsPatch` from the body.
fn parse_settings(body: &[u8]) -> Result<SettingsPatch, Problem> {
    let obj = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(o)) => o,
        _ => return Err(bad_request("Body must be a JSON object.")),
    };
    let mut p = SettingsPatch::default();
    for (k, v) in obj {
        match (k.as_str(), v) {
            ("hub_role", Value::Bool(b)) => p.hub_role = Some(b),
            ("listen_lan", Value::Bool(b)) => p.listen_lan = Some(b),
            ("custody_opt_in", Value::Bool(b)) => p.custody_opt_in = Some(b),
            ("quotas", Value::Object(q)) => {
                for (name, v) in q {
                    let class = json::quota_class(&name).ok_or_else(|| {
                        bad_request(format!(
                            "{name:?} is not a quota class (kb, update, patch, sync, object, custody, foreign, transit)."
                        ))
                    })?;
                    let quota = match v {
                        Value::Null => None,
                        Value::Number(n) if n.as_u64().is_some() => n.as_u64(),
                        _ => {
                            return Err(bad_request(format!(
                                "quota {name:?} must be a non-negative integer or null."
                            )))
                        }
                    };
                    p.quotas.push((class, quota));
                }
            }
            (other, _) => {
                return Err(bad_request(format!(
                    "{other:?} is not a fabric setting (hub_role, listen_lan, custody_opt_in, quotas) or has the wrong type."
                )))
            }
        }
    }
    Ok(p)
}

async fn settings(_lo: LoopbackOnly, State(api): State<Arc<ApiState>>, body: Bytes) -> Response {
    let patch = match parse_settings(&body) {
        Ok(p) => p,
        Err(p) => return p.into_response(),
    };
    let quotas = !patch.quotas.is_empty();
    let h = match handle(&api) {
        Ok(h) => h,
        Err(p) => return p.into_response(),
    };
    // the write and the carrier's follow-up run to their end in a task of their own (as
    // `PATCH /relay/settings`): a request dropped part-way never leaves the role changed and the
    // carrier on the old one
    let task = {
        let (api, h) = (Arc::clone(&api), Arc::clone(&h));
        tokio::spawn(async move {
            let s = h.patch_settings(patch).await?;
            // Layer 7 §5.11: the carrier follows the hub role (a no-op when nothing it reads moved)
            let relay = super::relay7::cell(&api);
            let _write = relay.write_lock().await;
            crate::daemon::relay::carrier_hook(&api).reconfigure(&relay.settings());
            Ok::<_, SyncError>(s)
        })
    };
    match task.await {
        Ok(Ok(s)) => {
            let q = h.quotas().await;
            h.refresh_facts().await;
            Json(json::settings(&s, &q)).into_response()
        }
        Ok(Err(SyncError::Fabric(e))) => fabric::problem(&e).into_response(),
        Ok(Err(SyncError::NotSaved(e))) => not_saved(
            "The settings could not be saved.",
            format!(
                "{} Free disk space, then try again. ({e})",
                match quotas {
                    true => "The quotas are saved, but no switch changed.",
                    false => "Nothing changed.",
                }
            ),
        )
        .into_response(),
        Err(e) => not_saved(
            "The settings could not be saved.",
            format!("the settings task failed: {e}"),
        )
        .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dashboard answers before the daemon has started the fabric: the
    /// routes say so, and keep "did not open" for a fabric that is down.
    #[tokio::test]
    async fn a_fabric_not_started_yet_is_starting_not_failed() {
        use crate::daemon::dashboard::api_v1::ApiConfig;
        use crate::daemon::dashboard::DashboardState;
        use crate::daemon::fabric::FabricConfig;
        use crate::daemon::DaemonLayout;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        let layout = DaemonLayout {
            root: dir.path().to_path_buf(),
            etc: dir.path().join("etc"),
        };
        let mut cfg = ApiConfig::new(layout.clone(), false);
        cfg.persist_auth = false;
        let dash = std::sync::RwLock::new(DashboardState::new("t"));
        let api = ApiState::new(Arc::new(dash), cfg);

        let p = handle(&api).unwrap_err();
        assert_eq!(p.status, 503);
        assert_eq!(p.title, "Messaging is starting; try again in a moment.");
        assert_eq!(p.detail, None);
        let r = status(State(api.clone())).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("Messaging is starting"));

        // Started without an identity: there, and down.
        let down = fabric::start(FabricConfig::production(&layout, None), None, &api).await;
        api.insert_ext(down);
        let p = handle(&api).unwrap_err();
        assert_eq!(p.title, "Messaging is not running on this node.");
        assert!(p.detail.unwrap().contains("did not open"));
    }

    #[test]
    fn settings_body() {
        let p = parse_settings(
            br#"{"hub_role":true,"listen_lan":false,"quotas":{"kb":1000,"custody":null}}"#,
        )
        .unwrap();
        assert_eq!(p.hub_role, Some(true));
        assert_eq!(p.listen_lan, Some(false));
        assert_eq!(p.custody_opt_in, None);
        assert_eq!(p.quotas.len(), 2);
        for bad in [
            &br#"{"hub_role":"on"}"#[..],
            br#"{"quotas":{"human":5}}"#,
            br#"{"quotas":{"kb":-1}}"#,
            br#"{"quotas":{"msg":5}}"#,
            br#"{"request_quota":5}"#,
            br#"[]"#,
        ] {
            assert!(
                parse_settings(bad).is_err(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    /// Layer 7 §7.5 (row D9): the offer's gateway fact is additive; the
    /// bundle text is untouched and no gateway leaves the offer as before.
    #[test]
    fn the_offer_names_the_gateway_only_while_there_is_one() {
        use crate::daemon::relay::settings::{CarrierKind, CarrierMode};
        let before = serde_json::json!({
            "schema": 1,
            "code": "ABCD-EFGH",
            "address": "192.168.1.4:11183",
            "card": {"text": "C"},
            "bundle": {"text": "111HUB:C:ABCDEFGH:"},
        });
        let mut v = before.clone();
        with_gateway(&mut v, None);
        assert_eq!(v, before);
        assert!(v.get("gateway").is_none());
        with_gateway(
            &mut v,
            Some(GatewayOffer {
                carrier: CarrierKind::Ntfy,
                mode: CarrierMode::FiveB,
            }),
        );
        assert_eq!(
            v["gateway"],
            serde_json::json!({"carrier": "ntfy", "mode": "5B"})
        );
        // every other key as it was, the bundle text included
        let mut rest = v.clone();
        rest.as_object_mut().unwrap().remove("gateway");
        assert_eq!(rest, before);
        // a non-object is left alone (never panics)
        let mut odd = serde_json::json!([]);
        with_gateway(
            &mut odd,
            Some(GatewayOffer {
                carrier: CarrierKind::Ntfy,
                mode: CarrierMode::FiveA,
            }),
        );
        assert_eq!(odd, serde_json::json!([]));
    }

    #[test]
    fn enroll_body() {
        let r = parse_enroll(br#"{"address":"192.168.1.4:11183","code":"ABCD-EFGH"}"#).unwrap();
        assert_eq!(r.address, HubAddr::Ip("192.168.1.4:11183".parse().unwrap()));
        assert!(r.card.is_none());
        let r = parse_enroll(br#"{"address":"[fe80::1]:11183","code":"x","card":"C"}"#).unwrap();
        assert_eq!(r.card.as_deref(), Some("C"));
        // a host name is accepted (U2: the Settings page sends host:port)
        let r = parse_enroll(br#"{"address":" Hub-1.local:11183 ","code":"x"}"#).unwrap();
        assert_eq!(r.address, HubAddr::Name("hub-1.local".into(), 11183));
        assert_eq!(r.address.to_string(), "hub-1.local:11183");
        for bad in [
            &br#"{"address":"10.0.0.1","code":"x"}"#[..],
            br#"{"address":"hub.local","code":"x"}"#,
            br#"{"address":"hub.local:0","code":"x"}"#,
            br#"{"address":"hub.local:70000","code":"x"}"#,
            br#"{"address":"hub.local:+80","code":"x"}"#,
            br#"{"address":"http://hub.local:11183","code":"x"}"#,
            br#"{"address":"hub.local:11183/x","code":"x"}"#,
            br#"{"address":"-hub:11183","code":"x"}"#,
            br#"{"address":"hub..local:11183","code":"x"}"#,
            br#"{"address":"hub_1:11183","code":"x"}"#,
            br#"{"address":"10.0.0.1:0","code":"x"}"#,
            br#"{"address":"1.2.3:11183","code":"x"}"#,
            br#"{"address":"999.1.1.1:11183","code":"x"}"#,
            br#"{"address":"123:11183","code":"x"}"#,
            // F2 review m1: literals that name no peer
            br#"{"address":"0.0.0.0:11183","code":"x"}"#,
            br#"{"address":"[::]:11183","code":"x"}"#,
            br#"{"address":"224.0.0.1:11183","code":"x"}"#,
            br#"{"address":"255.255.255.255:11183","code":"x"}"#,
            br#"{"address":"[ff02::1]:11183","code":"x"}"#,
            br#"{"address":"[::ffff:0.0.0.0]:11183","code":"x"}"#,
            br#"{"code":"x"}"#,
            br#"{"address":"10.0.0.1:1","code":5}"#,
            br#"{"address":"10.0.0.1:1","code":"x","extra":1}"#,
        ] {
            assert!(
                parse_enroll(bad).is_err(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        let p = parse_enroll(br#"{"address":"0.0.0.0:11183","code":"x"}"#)
            .err()
            .expect("refused");
        assert!(p.detail.as_deref().unwrap().contains("host:port"), "{p:?}");
        let long = format!("{}:1", "a".repeat(254));
        assert!(parse_hub_addr(&long).is_none());
        assert!(parse_hub_addr(&format!("{}:1", "a".repeat(253))).is_some());
    }

    #[tokio::test]
    async fn names_resolve_and_literals_pass_through() {
        let lit = HubAddr::Ip("10.1.2.3:11183".parse().unwrap());
        assert_eq!(
            resolve(&lit).await.unwrap(),
            "10.1.2.3:11183".parse::<SocketAddr>().unwrap()
        );
        // `localhost` resolves from /etc/hosts on every Linux host
        let a = resolve(&HubAddr::Name("localhost".into(), 11183))
            .await
            .unwrap();
        assert!(a.ip().is_loopback() && a.port() == 11183, "{a}");
        // the reserved `.invalid` TLD never resolves (RFC 6761)
        let p = resolve(&HubAddr::Name("hub.invalid".into(), 11183))
            .await
            .unwrap_err();
        assert_eq!(p.status, 502);
        assert_eq!(p.code, "upstream_error");
    }
}
