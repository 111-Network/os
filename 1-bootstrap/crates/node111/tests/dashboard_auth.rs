//! Layer 4 R1 acceptance (os/4-interface/README.md §1, §11; api/README.md):
//! pairing auth (401 → pair → 200, wrong code, rate limit, rotation, logout),
//! loopback bypass, Host guard matrix, CSRF (content-type + Origin/Host),
//! static UI serving (fixture dist + embedded/notice), the `/v1` legacy page,
//! and `/api/v1/events` (reset, Last-Event-ID replay, live, keep-alive).
//! Then the contract's routes in both directions (`plan/cross-layer/test-system/options.md` §4 N1):
//! every operation of `openapi.yaml` reaches a handler, every served route is in it.
//!
//! Peer simulation: a server is either served with real `ConnectInfo`
//! (loopback socket ⇒ loopback peer) or with axum's `MockConnectInfo(addr)`
//! layer, which makes every request look like it came from `addr` (how a LAN
//! peer is simulated over a loopback socket — no production test hook).

mod common;

use axum::extract::connect_info::MockConnectInfo;
use axum::extract::{MatchedPath, Request};
use axum::http::HeaderValue;
use axum::middleware::{self, Next};
use axum::response::Response;
use node111::daemon::dashboard::api_v1::auth;
use node111::daemon::dashboard::{
    routes, serve_listener, ApiConfig, ApiState, DashboardState, SharedState,
};
use node111::daemon::DaemonLayout;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- harness

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {:?}", self.body))
    }
    /// Assert an RFC 9457 problem with this status + code.
    fn problem(&self, status: u16, code: &str) {
        assert_eq!(self.status, status, "body: {}", self.body);
        assert_eq!(
            self.header("content-type"),
            Some("application/problem+json"),
            "{}",
            self.body
        );
        let p = self.json();
        assert_eq!(p["code"], code, "{p}");
        assert_eq!(p["status"], status);
        assert!(p["title"].is_string() && p["type"].is_string(), "{p}");
    }
}

fn dechunk(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some((size, after)) = rest.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || after.len() < n {
            break;
        }
        out.push_str(&after[..n]);
        rest = after[n..].trim_start_matches("\r\n");
    }
    out
}

/// Send one HTTP/1.1 request. `host: None` omits the Host header (sent as HTTP/1.0).
fn send(
    port: u16,
    method: &str,
    path: &str,
    host: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> TcpStream {
    let mut conn = TcpStream::connect(("127.0.0.1", port)).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut req = match host {
        Some(h) => format!("{method} {path} HTTP/1.1\r\nHost: {h}\r\nConnection: close\r\n"),
        None => format!("{method} {path} HTTP/1.0\r\n"),
    };
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    if let Some(b) = body {
        req.push_str(b);
    }
    conn.write_all(req.as_bytes()).unwrap();
    conn
}

/// One request, answered whole ([`send`]).
fn request(
    port: u16,
    method: &str,
    path: &str,
    host: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Resp {
    let mut raw = Vec::new();
    send(port, method, path, host, headers, body)
        .read_to_end(&mut raw)
        .unwrap();
    parse_resp(&raw)
}

/// One request, its answer read no further than the length it states: `/api/v1/events` never ends.
fn request_head(
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Resp {
    let mut conn = send(port, method, path, Some(host), headers, body);
    let (mut raw, mut buf) = (Vec::new(), [0u8; 4096]);
    let whole = |raw: &[u8]| {
        let Some(head) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            return false;
        };
        let stated = parse_resp(raw)
            .header("content-length")
            .map_or(0, |n| n.parse::<usize>().unwrap());
        raw.len() >= head + 4 + stated
    };
    while !whole(&raw) {
        match conn.read(&mut buf).unwrap() {
            0 => break,
            n => raw.extend_from_slice(&buf[..n]),
        }
    }
    parse_resp(&raw)
}

fn parse_resp(raw: &[u8]) -> Resp {
    let raw = String::from_utf8_lossy(raw).into_owned();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked")
    });
    Resp {
        status,
        body: if chunked {
            dechunk(body)
        } else {
            body.to_string()
        },
        headers,
    }
}

fn get(port: u16, path: &str) -> Resp {
    request(port, "GET", path, Some("127.0.0.1"), &[], None)
}

fn get_with(port: u16, path: &str, headers: &[(&str, &str)]) -> Resp {
    request(port, "GET", path, Some("127.0.0.1"), headers, None)
}

fn post_json(port: u16, path: &str, body: &str, headers: &[(&str, &str)]) -> Resp {
    let mut h = vec![("Content-Type", "application/json")];
    h.extend_from_slice(headers);
    request(port, "POST", path, Some("127.0.0.1"), &h, Some(body))
}

/// Read an SSE response until `done(text)` or the deadline; returns the text.
fn sse_read(
    port: u16,
    headers: &[(&str, &str)],
    deadline: Duration,
    done: impl Fn(&str) -> bool,
) -> String {
    let mut conn = TcpStream::connect(("127.0.0.1", port)).unwrap();
    conn.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut req = "GET /api/v1/events HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: text/event-stream\r\n"
        .to_string();
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    conn.write_all(req.as_bytes()).unwrap();
    let start = Instant::now();
    let mut acc = Vec::new();
    let mut buf = [0u8; 4096];
    while start.elapsed() < deadline {
        match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
            Err(_) => {} // timeout tick
        }
        if done(&String::from_utf8_lossy(&acc)) {
            break;
        }
    }
    String::from_utf8_lossy(&acc).into_owned()
}

/// Parsed SSE frames `(id, event, data)` from a raw (chunked) response.
fn frames(raw: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for block in raw.split("\n\n") {
        let (mut id, mut ev, mut data) = (String::new(), String::new(), String::new());
        for line in block.lines() {
            if let Some(v) = line.strip_prefix("id: ") {
                id = v.to_string();
            } else if let Some(v) = line.strip_prefix("event: ") {
                ev = v.to_string();
            } else if let Some(v) = line.strip_prefix("data: ") {
                data = v.to_string();
            }
        }
        if !ev.is_empty() {
            out.push((id, ev, data));
        }
    }
    out
}

struct Node {
    api: Arc<ApiState>,
    _dir: tempfile::TempDir,
}

fn node_with(lan: bool, tweak: impl FnOnce(&mut ApiConfig)) -> Node {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("state")).unwrap();
    let layout = DaemonLayout {
        root: dir.path().to_path_buf(),
        etc: dir.path().join("etc"),
    };
    let mut cfg = ApiConfig::new(layout, lan);
    cfg.keepalive = Duration::from_millis(150);
    tweak(&mut cfg);
    let dash: SharedState = Arc::new(RwLock::new(DashboardState::new("2026.10.13")));
    Node {
        api: ApiState::new(dash, cfg),
        _dir: dir,
    }
}

fn node() -> Node {
    node_with(false, |_| {})
}

/// Serve `api`; `peer: None` = real ConnectInfo (loopback socket), else every
/// request appears to come from `peer`.
async fn serve(api: &Arc<ApiState>, peer: Option<&str>) -> u16 {
    serve_app(routes::app(Arc::clone(api)), peer).await
}

async fn serve_app(app: axum::Router, peer: Option<&str>) -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    match peer {
        None => {
            tokio::spawn(serve_listener(listener, app));
        }
        Some(p) => {
            let addr: SocketAddr = p.parse().unwrap();
            let app = app.layer(MockConnectInfo(addr));
            tokio::spawn(async move { axum::serve(listener, app).await });
        }
    }
    port
}

fn pair_code(api: &ApiState) -> String {
    auth::read_pair_code(&api.layout.state_dir())
        .unwrap()
        .expect("pair file created at start")
}

fn cookie_of(r: &Resp) -> String {
    let sc = r.header("set-cookie").expect("Set-Cookie");
    let v = sc.split(';').next().unwrap();
    v.strip_prefix("s111=").expect("s111 cookie").to_string()
}

// ---------------------------------------------------------------- auth

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lan_peer_pairs_401_then_200_then_logout() {
    let n = node();
    let lan = serve(&n.api, Some("192.168.1.50:40000")).await;

    // pair file exists, 0600, valid code
    let pf = n.api.layout.state_dir().join(auth::PAIR_FILE);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(pf.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let code = pair_code(&n.api);
    assert!(auth::normalize_code(&code).is_some(), "{code}");

    // unpaired LAN peer: every gated /api/v1 route is 401 problem+json
    for path in [
        "/api/v1/events",
        "/api/v1/status",
        "/api/v1/services",
        "/api/v1/settings",
    ] {
        get(lan, path).problem(401, "unauthenticated");
    }
    // ... and so are the Layer 1 seam and the minimal page (node facts)
    get(lan, "/api/status").problem(401, "unauthenticated");
    get(lan, "/v1").problem(401, "unauthenticated");
    // the UI (to reach /pair) and the bare health probe stay open
    assert_eq!(get(lan, "/").status, 200);
    assert!(matches!(get(lan, "/health").status, 200 | 503));
    let s = get(lan, "/api/v1/auth/session");
    assert_eq!(s.status, 200);
    let v = s.json();
    assert_eq!(v["loopback"], false);
    assert_eq!(v["paired"], false);
    assert_eq!(v["lan_enabled"], false);
    assert!(v["created"].is_null());

    // wrong code → 401
    post_json(lan, "/api/v1/auth/pair", r#"{"code":"0000-0000"}"#, &[])
        .problem(401, "unauthenticated");
    // malformed body → 400
    post_json(lan, "/api/v1/auth/pair", r#"{"nope":1}"#, &[]).problem(400, "bad_request");

    // right code, typed sloppily (lowercase, no dash, spaces)
    let sloppy = format!(" {} ", code.replace('-', "").to_lowercase());
    let r = post_json(
        lan,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{sloppy}"}}"#),
        &[],
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let sc = r.header("set-cookie").unwrap().to_string();
    for attr in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=15552000"] {
        assert!(sc.contains(attr), "{sc}");
    }
    let token = cookie_of(&r);
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
    let v = r.json();
    assert_eq!(v["schema"], 1);
    assert_eq!(v["paired"], true);
    assert_eq!(v["loopback"], false);
    assert!(v["created"].is_string());

    // sessions file: hash only, never the token
    let raw = std::fs::read_to_string(n.api.layout.state_dir().join(auth::SESSIONS_FILE)).unwrap();
    assert!(!raw.contains(&token), "token persisted in clear");
    let sf: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(sf["sessions"][0]["peer"], "192.168.1.50");
    assert_eq!(sf["sessions"][0]["hash"].as_str().unwrap().len(), 64);

    // paired: gated routes pass auth (R2's status answers 200, events streams 200)
    let cookie = format!("s111={token}");
    let r = get_with(lan, "/api/v1/status", &[("Cookie", &cookie)]);
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["auth"]["paired"], true);
    assert_eq!(r.json()["auth"]["loopback"], false);
    let sse = sse_read(lan, &[("Cookie", &cookie)], Duration::from_secs(3), |t| {
        t.contains("event: reset")
    });
    assert!(sse.starts_with("HTTP/1.1 200"), "{sse}");
    assert!(
        sse.to_ascii_lowercase()
            .contains("content-type: text/event-stream"),
        "{sse}"
    );
    let v = get_with(lan, "/api/v1/auth/session", &[("Cookie", &cookie)]).json();
    assert_eq!(v["paired"], true);
    assert!(v["created"].is_string());

    // the session opens the Layer 1 seam and the minimal page too
    assert_eq!(
        get_with(lan, "/api/status", &[("Cookie", &cookie)]).status,
        200
    );
    assert_eq!(get_with(lan, "/v1", &[("Cookie", &cookie)]).status, 200);

    // a forged/unknown token is still 401 ...
    let bogus = format!("s111={}", "a".repeat(64));
    get_with(lan, "/api/v1/status", &[("Cookie", &bogus)]).problem(401, "unauthenticated");
    // ... but cannot shadow a valid one sent alongside it
    let both = format!("{bogus}; s111={token}");
    assert_eq!(
        get_with(lan, "/api/v1/status", &[("Cookie", &both)]).status,
        200
    );

    // logout revokes (204 + cookie cleared) → 401 again
    let r = post_json(lan, "/api/v1/auth/logout", "{}", &[("Cookie", &cookie)]);
    assert_eq!(r.status, 204);
    assert!(r.header("set-cookie").unwrap().contains("Max-Age=0"));
    get_with(lan, "/api/v1/status", &[("Cookie", &cookie)]).problem(401, "unauthenticated");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rate_limit_per_peer_then_rotation_after_twenty() {
    let n = node();
    let a = serve(&n.api, Some("192.168.1.10:1000")).await;
    let b = serve(&n.api, Some("192.168.1.11:1000")).await;
    let code = pair_code(&n.api);

    for _ in 0..auth::FAILS_PER_PEER {
        post_json(a, "/api/v1/auth/pair", r#"{"code":"0000-0000"}"#, &[])
            .problem(401, "unauthenticated");
    }
    // 6th attempt from the same peer: 429 even with the right code
    let r = post_json(
        a,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{code}"}}"#),
        &[],
    );
    r.problem(429, "rate_limited");
    let retry: u64 = r.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=60).contains(&retry));
    // another peer is not limited by A's failures
    assert_eq!(
        post_json(
            b,
            "/api/v1/auth/pair",
            &format!(r#"{{"code":"{code}"}}"#),
            &[]
        )
        .status,
        200
    );

    // 20 failures in total (4 peers × 5, each under its own limit) rotate the code
    let n = node();
    let mut ports = Vec::new();
    for i in 0..4 {
        ports.push(serve(&n.api, Some(&format!("10.0.0.{}:9", 20 + i))).await);
    }
    let old = pair_code(&n.api);
    for p in &ports {
        for _ in 0..auth::FAILS_PER_PEER {
            post_json(*p, "/api/v1/auth/pair", r#"{"code":"0000-0000"}"#, &[])
                .problem(401, "unauthenticated");
        }
    }
    let new = pair_code(&n.api);
    assert_ne!(
        old,
        new,
        "code must rotate after {} failures",
        auth::FAILS_BEFORE_ROTATE
    );
    let fresh = serve(&n.api, Some("10.0.0.99:9")).await;
    post_json(
        fresh,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{old}"}}"#),
        &[],
    )
    .problem(401, "unauthenticated");
    assert_eq!(
        post_json(
            fresh,
            "/api/v1/auth/pair",
            &format!(r#"{{"code":"{new}"}}"#),
            &[]
        )
        .status,
        200
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_rotation_revokes_running_sessions() {
    let n = node();
    let lan = serve(&n.api, Some("192.168.1.60:1")).await;
    let code = pair_code(&n.api);
    let r = post_json(
        lan,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{code}"}}"#),
        &[],
    );
    let cookie = format!("s111={}", cookie_of(&r));
    assert_eq!(
        get_with(lan, "/api/v1/auth/session", &[("Cookie", &cookie)]).json()["paired"],
        true
    );
    // an open event stream of that session ...
    let api = Arc::clone(&n.api);
    let state_dir = n.api.layout.state_dir();
    let rotator = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        // `111 dashboard rotate` writes the files; the running daemon sees it
        let new = auth::rotate_files(&state_dir).unwrap();
        api.events
            .publish("status", &serde_json::json!({"after": "rotate"}));
        new
    });
    let c2 = cookie.clone();
    let raw = tokio::task::spawn_blocking(move || {
        sse_read(lan, &[("Cookie", &c2)], Duration::from_secs(3), |_| false)
    })
    .await
    .unwrap();
    let new = rotator.await.unwrap();
    // ... got its reset frame, then was cut before the post-rotation frame
    assert!(raw.contains("event: reset"), "{raw}");
    assert!(
        !raw.contains("after"),
        "revoked stream still delivering: {raw}"
    );
    assert_ne!(new, code);
    get_with(lan, "/api/v1/status", &[("Cookie", &cookie)]).problem(401, "unauthenticated");
    post_json(
        lan,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{code}"}}"#),
        &[],
    )
    .problem(401, "unauthenticated");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn loopback_peers_bypass_auth() {
    let n = node();
    // real ConnectInfo over the loopback socket
    let real = serve(&n.api, None).await;
    let sse = sse_read(real, &[], Duration::from_secs(3), |t| {
        t.contains("event: reset")
    });
    assert!(sse.starts_with("HTTP/1.1 200"), "{sse}");
    assert_eq!(get(real, "/api/v1/status").json()["auth"]["loopback"], true);
    let v = get(real, "/api/v1/auth/session").json();
    assert_eq!(v["loopback"], true);
    assert_eq!(v["paired"], false);
    // IPv6 loopback and v4-mapped loopback count too
    for peer in ["[::1]:5000", "[::ffff:127.0.0.1]:5000", "127.0.0.2:1"] {
        let p = serve(&n.api, Some(peer)).await;
        assert_eq!(get(p, "/api/v1/status").json()["auth"]["loopback"], true);
    }
    // a LAN peer does not
    let lan = serve(&n.api, Some("[fe80::1]:5000")).await;
    get(lan, "/api/v1/status").problem(401, "unauthenticated");
}

// ---------------------------------------------------------------- host guard

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_guard_matrix() {
    let off = node();
    let port = serve(&off.api, None).await;
    let allowed = [
        "127.0.0.1",
        "127.0.0.1:11180",
        "localhost",
        "localhost:80",
        "LOCALHOST",
        "[::1]",
        "[::1]:11180",
        "111.localhost",
        "111.localhost:11180",
    ];
    for h in allowed {
        let r = request(port, "GET", "/health", Some(h), &[], None);
        assert!(matches!(r.status, 200 | 503), "{h} refused: {}", r.status);
    }
    let refused = [
        "evil.com",
        "127.0.0.1.evil.com",
        "localhost.evil.com",
        "111.local.evil.com",
        "evil.111.localhost",
        "111-.local",
        "111-x.local",
        "[::2]",
        "::1",
        "[::1",
        "127.0.0.1:",
        "127.0.0.1:99999",
        "127.0.0.1:80x",
        "192.168.1.5", // own address, but LAN is off
        "111.local",   // announced only with LAN on
        "111-2.local",
    ];
    for h in refused {
        let r = request(port, "GET", "/health", Some(h), &[], None);
        r.problem(400, "bad_request");
        assert_eq!(r.json()["title"], "refused Host header");
    }
    // no Host at all (HTTP/1.0 probe) passes
    let r = request(port, "GET", "/health", None, &[], None);
    assert!(matches!(r.status, 200 | 503), "{}", r.status);

    // LAN on: the node's own addresses and `.local` names are allowed, other IPs still refused
    let on = node_with(true, |_| {});
    on.api.set_own_addrs(vec![
        "192.168.1.5".parse::<IpAddr>().unwrap(),
        "fe80::1".parse().unwrap(),
    ]);
    let port = serve(&on.api, None).await;
    for h in [
        "192.168.1.5",
        "192.168.1.5:11180",
        "[fe80::1]",
        "111.local",
        "111.local.",
        "111-2.local",
        "111-12.local:80",
    ] {
        let r = request(port, "GET", "/health", Some(h), &[], None);
        assert!(matches!(r.status, 200 | 503), "{h} refused with LAN on");
    }
    for h in [
        "192.168.1.6",
        "10.0.0.1:80",
        "[fe80::2]",
        "evil.com",
        "111-.local",
        "111-x.local",
        "111.local.evil.com",
    ] {
        request(port, "GET", "/health", Some(h), &[], None).problem(400, "bad_request");
    }
    // the guard covers /api/v1 and static too
    request(
        port,
        "GET",
        "/api/v1/auth/session",
        Some("evil.com"),
        &[],
        None,
    )
    .problem(400, "bad_request");
    request(port, "GET", "/", Some("evil.com"), &[], None).problem(400, "bad_request");
}

// ---------------------------------------------------------------- CSRF

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn csrf_content_type_and_origin() {
    let n = node();
    let port = serve(&n.api, None).await; // loopback: CSRF still applies

    // no / wrong content type → 415 problem bad_request (before auth or handler)
    request(
        port,
        "POST",
        "/api/v1/auth/logout",
        Some("127.0.0.1"),
        &[],
        None,
    )
    .problem(415, "bad_request");
    request(
        port,
        "POST",
        "/api/v1/node/restart",
        Some("127.0.0.1"),
        &[("Content-Type", "text/plain")],
        Some("{}"),
    )
    .problem(415, "bad_request");
    request(
        port,
        "POST",
        "/api/v1/auth/pair",
        Some("127.0.0.1"),
        &[("Content-Type", "application/x-www-form-urlencoded")],
        Some("code=x"),
    )
    .problem(415, "bad_request");
    request(
        port,
        "PATCH",
        "/api/v1/settings",
        Some("127.0.0.1"),
        &[],
        Some("{}"),
    )
    .problem(415, "bad_request");

    // Origin present and ≠ Host → 403 bad_request
    let host = format!("127.0.0.1:{port}");
    for origin in [
        "http://evil.com",
        "null",
        "https://127.0.0.1",
        "http://127.0.0.1",
    ] {
        request(
            port,
            "POST",
            "/api/v1/auth/logout",
            Some(&host),
            &[("Content-Type", "application/json"), ("Origin", origin)],
            Some("{}"),
        )
        .problem(403, "bad_request");
    }
    // same-origin (and charset param) passes
    let origin = format!("http://127.0.0.1:{port}");
    let r = request(
        port,
        "POST",
        "/api/v1/auth/logout",
        Some(&host),
        &[
            ("Content-Type", "application/json; charset=utf-8"),
            ("Origin", &origin),
        ],
        Some("{}"),
    );
    assert_eq!(r.status, 204, "{}", r.body);
    // no Origin at all (non-browser client) passes
    assert_eq!(
        post_json(port, "/api/v1/auth/logout", "{}", &[]).status,
        204
    );
    // GETs are never CSRF-checked
    let r = request(
        port,
        "GET",
        "/api/v1/auth/session",
        Some(&host),
        &[("Origin", "http://evil.com")],
        None,
    );
    assert_eq!(r.status, 200);
}

// ---------------------------------------------------------------- static UI

fn fixture_dist() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let w = |rel: &str, body: &[u8]| {
        let p = d.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    w(
        "index.html",
        b"<!doctype html><title>111 node</title><div id=root></div>",
    );
    w("assets/index-Ab12Cd.js", b"console.log(1)");
    w("assets/index-Ab12Cd.css", b"body{}");
    w("fonts/GeistMono-Variable.woff2", b"wOF2");
    w("fonts/LICENSE-geist.txt", b"license");
    w("favicon.svg", b"<svg/>");
    w(".secret", b"no");
    d
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn static_ui_from_fixture_dist() {
    let dist = fixture_dist();
    let ui = dist.path().to_path_buf();
    let n = node_with(false, move |c| c.ui_dir = Some(ui));
    let port = serve(&n.api, Some("192.168.1.77:1")).await; // unpaired LAN peer: static is open

    let r = get(port, "/");
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("text/html; charset=utf-8"));
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(r.header("x-frame-options"), Some("DENY"));
    assert!(r.body.contains("111 node"));
    let etag = r.header("etag").unwrap().to_string();
    // revalidation
    let r = get_with(port, "/", &[("If-None-Match", &etag)]);
    assert_eq!(r.status, 304);
    assert!(r.body.is_empty());

    let cases = [
        (
            "/assets/index-Ab12Cd.js",
            "text/javascript; charset=utf-8",
            "public, max-age=31536000, immutable",
        ),
        (
            "/assets/index-Ab12Cd.css",
            "text/css; charset=utf-8",
            "public, max-age=31536000, immutable",
        ),
        ("/fonts/GeistMono-Variable.woff2", "font/woff2", "no-cache"),
        (
            "/fonts/LICENSE-geist.txt",
            "text/plain; charset=utf-8",
            "no-cache",
        ),
        ("/favicon.svg", "image/svg+xml", "no-cache"),
        ("/index.html", "text/html; charset=utf-8", "no-cache"),
    ];
    for (path, ctype, cache) in cases {
        let r = get(port, path);
        assert_eq!(r.status, 200, "{path}");
        assert_eq!(r.header("content-type"), Some(ctype), "{path}");
        assert_eq!(r.header("cache-control"), Some(cache), "{path}");
    }
    let head = request(
        port,
        "HEAD",
        "/assets/index-Ab12Cd.js",
        Some("127.0.0.1"),
        &[],
        None,
    );
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());

    for path in [
        "/missing.js",
        "/.secret",
        "/assets/../.secret",
        "/assets/%2e%2e/.secret",
        "/assets/",
    ] {
        assert_eq!(get(port, path).status, 404, "{path}");
    }
    // unknown API paths are problem+json, not the SPA
    get(port, "/api/v1/nope").problem(404, "not_found");
    // static is GET-only
    assert_eq!(
        request(port, "DELETE", "/", Some("127.0.0.1"), &[], None).status,
        405
    );
    assert_eq!(
        request(
            port,
            "POST",
            "/assets/index-Ab12Cd.js",
            Some("127.0.0.1"),
            &[],
            None
        )
        .status,
        405
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn embedded_ui_or_notice_and_legacy_page() {
    let n = node();
    let port = serve(&n.api, None).await;
    let r = get(port, "/");
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("text/html; charset=utf-8"));
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    if routes::ui_embedded() {
        // the UI build's own markup is the UI tasks' business; only "not the notice"
        assert!(!r.body.contains("dashboard UI not built"));
    } else {
        assert!(r.body.contains("111 node"), "{}", r.body);
        assert!(r.body.contains("dashboard UI not built"), "{}", r.body);
    }
    // the Layer 1 minimal page lives at /v1 now
    let r = get(port, "/v1");
    assert_eq!(r.status, 200);
    assert!(r.body.contains("111 node"));
    for banned in ["mnemonic", "keyset", "BIP-39"] {
        assert!(!r.body.contains(banned), "/v1 leaks {banned}");
    }
    // Layer 1 assets that are not the page are never served
    for p in [
        "/lora-table.toml",
        "/assets/lora-table.toml",
        "/rns/config.toml.tmpl",
    ] {
        assert_eq!(get(port, p).status, 404, "{p}");
    }
}

// ---------------------------------------------------------------- events

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_reset_replay_live_and_keepalive() {
    let n = node();
    let port = serve(&n.api, None).await;
    let head0 = n.api.events.head();

    // fresh client: first frame is reset{expired} carrying the head id
    let raw = sse_read(port, &[], Duration::from_secs(3), |t| {
        t.contains("event: reset")
    });
    let f = frames(&raw);
    assert_eq!(f[0].1, "reset", "{raw}");
    assert_eq!(f[0].2, r#"{"reason":"expired"}"#);
    assert_eq!(f[0].0, head0.to_string());

    // keep-alive comment while idle (interval shortened to 150 ms here)
    let raw = sse_read(port, &[], Duration::from_secs(3), |t| {
        t.contains(": keep-alive")
    });
    assert!(
        raw.contains("\n: keep-alive\n") || raw.contains(": keep-alive\n"),
        "{raw}"
    );

    // replay from the ring
    let id1 = n.api.events.publish("status", &serde_json::json!({"n": 1}));
    let id2 = n
        .api
        .events
        .publish("services", &serde_json::json!({"services": []}));
    let id3 = n
        .api
        .events
        .publish("proposal", &serde_json::json!({"id": "prop-1"}));
    assert!(id1 > head0 && id2 == id1 + 1 && id3 == id2 + 1);
    let last = id1.to_string();
    let raw = sse_read(
        port,
        &[("Last-Event-ID", &last)],
        Duration::from_secs(3),
        |t| t.contains(&format!("id: {id3}")),
    );
    let f = frames(&raw);
    assert_eq!(
        f.iter()
            .map(|x| (x.0.clone(), x.1.clone()))
            .collect::<Vec<_>>(),
        vec![
            (id2.to_string(), "services".to_string()),
            (id3.to_string(), "proposal".to_string())
        ],
        "{raw}"
    );
    assert_eq!(f[1].2, r#"{"id":"prop-1"}"#);

    // an id from a previous daemon lifetime → reset{restart}
    let raw = sse_read(
        port,
        &[("Last-Event-ID", "5")],
        Duration::from_secs(3),
        |t| t.contains("event: reset"),
    );
    assert_eq!(frames(&raw)[0].2, r#"{"reason":"restart"}"#);

    // live: resume at head, then publish
    let api = Arc::clone(&n.api);
    let head = id3.to_string();
    let publisher = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        api.events.publish("agent", &serde_json::json!({"seq": 7}))
    });
    let raw = tokio::task::spawn_blocking(move || {
        sse_read(
            port,
            &[("Last-Event-ID", &head)],
            Duration::from_secs(5),
            |t| t.contains("event: agent"),
        )
    })
    .await
    .unwrap();
    let id4 = publisher.await.unwrap();
    let f = frames(&raw);
    assert_eq!(
        f.len(),
        1,
        "no reset/replay expected when resuming at head: {raw}"
    );
    assert_eq!(
        f[0],
        (
            id4.to_string(),
            "agent".to_string(),
            r#"{"seq":7}"#.to_string()
        )
    );
}

// ---------------------------------------------------------------- headers + problems

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn security_headers_on_every_response() {
    let dist = fixture_dist();
    let ui = dist.path().to_path_buf();
    let n = node_with(false, move |c| c.ui_dir = Some(ui));
    let port = serve(&n.api, None).await;
    for path in [
        "/",
        "/assets/index-Ab12Cd.js",
        "/missing.js",
        "/health",
        "/api/status",
        "/api/v1/status",
        "/api/v1/nope",
    ] {
        let r = get(port, path);
        assert_eq!(
            r.header("content-security-policy"),
            Some(routes::CSP),
            "{path}"
        );
        assert_eq!(
            r.header("x-content-type-options"),
            Some("nosniff"),
            "{path}"
        );
        assert_eq!(r.header("referrer-policy"), Some("no-referrer"), "{path}");
    }
    let csp = routes::CSP;
    for directive in [
        "default-src 'self'",
        "script-src 'self';",
        "connect-src 'self'",
        "frame-ancestors 'none'",
        "base-uri 'self'",
        "form-action 'self'",
    ] {
        assert!(csp.contains(directive), "{directive}");
    }
    // refused Host answers carry them too
    let r = request(port, "GET", "/", Some("evil.com"), &[], None);
    assert_eq!(r.header("content-security-policy"), Some(routes::CSP));

    // /v1: same policy, plus the hash of its one inline script (and only that)
    let r = get(port, "/v1");
    assert_eq!(r.status, 200);
    let v1 = r.header("content-security-policy").unwrap();
    let body = &r.body;
    let open = body.find("<script>").unwrap() + "<script>".len();
    let close = open + body[open..].find("</script>").unwrap();
    use sha2::Digest;
    let want = routes::base64(&sha2::Sha256::digest(&body.as_bytes()[open..close]));
    assert!(
        v1.contains(&format!("script-src 'self' 'sha256-{want}';")),
        "{v1}"
    );
    assert_eq!(v1.replace(&format!(" 'sha256-{want}'"), ""), routes::CSP);
}

#[test]
fn base64_vectors() {
    for (raw, enc) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(routes::base64(raw.as_bytes()), enc, "{raw}");
    }
    // a script with no inline <script> keeps the strict policy verbatim
    assert_eq!(routes::csp_with_inline_scripts("<p>hi</p>"), routes::CSP);
}

/// POST with a body far above axum's 2 MiB default limit; the writer runs on
/// its own thread (the server answers 413 before reading it all).
fn post_oversized(port: u16, path: &str) -> Resp {
    let mut conn = TcpStream::connect(("127.0.0.1", port)).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let len = 3 << 20;
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {len}\r\n\r\n"
    );
    let mut w = conn.try_clone().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = w.write_all(head.as_bytes());
        let chunk = vec![b' '; 64 * 1024];
        for _ in 0..(len / chunk.len()) {
            if w.write_all(&chunk).is_err() {
                break;
            }
        }
    });
    let mut raw = Vec::new();
    let _ = conn.read_to_end(&mut raw);
    let _ = writer.join();
    let raw = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked")
    });
    Resp {
        status,
        body: if chunked {
            dechunk(body)
        } else {
            body.to_string()
        },
        headers,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn framework_errors_are_problem_json() {
    let n = node();
    let port = serve(&n.api, None).await;
    // unknown API route, any method: 404 (not the static catch-all's 405)
    post_json(port, "/api/v1/proposals/not-a-ulid/decide", "{}", &[]).problem(404, "not_found");
    request(port, "DELETE", "/api/v1/nope", Some("127.0.0.1"), &[], None).problem(404, "not_found");
    // wrong method on a real route: 405 problem, Allow kept
    let r = get(port, "/api/v1/node/restart");
    r.problem(405, "bad_request");
    assert!(
        r.header("allow").is_some_and(|a| a.contains("POST")),
        "{:?}",
        r.headers
    );
    // Path<String> rejection (not UTF-8): 400 problem with the reason as detail
    let r = get(port, "/api/v1/services/%FF");
    r.problem(400, "bad_request");
    assert!(r.json()["detail"].as_str().is_some_and(|d| !d.is_empty()));
    // oversized body (axum's 2 MiB default limit): 413 problem
    let r = tokio::task::spawn_blocking(move || post_oversized(port, "/api/v1/auth/pair"))
        .await
        .unwrap();
    r.problem(413, "bad_request");
    // the Layer 1 seam is GET-only: 405 there is problem+json as well
    request(port, "POST", "/api/status", Some("127.0.0.1"), &[], None).problem(405, "bad_request");
    // a doubled slash routes nowhere (axum does not collapse it): the unknown
    // API route, any method, with a bearer too — not the catch-all's bare 405
    let token = auth::DaemonToken::mint().unwrap();
    n.api.insert_ext(token.clone());
    let json = [
        ("Content-Type", "application/json"),
        ("Authorization", &bearer(&token)),
    ];
    for path in [
        "//api/v1/node/restart",
        "//api/v1/status",
        "///api/status",
        "/api",
    ] {
        for method in ["POST", "GET", "DELETE"] {
            request(port, method, path, Some("127.0.0.1"), &json, Some("{}"))
                .problem(404, "not_found");
        }
    }
    // non-API paths keep their plain answers
    let r = get(port, "/missing.js");
    assert_eq!(r.status, 404);
    assert_ne!(r.header("content-type"), Some("application/problem+json"));
}

// ---------------------------------------------------------------- loopback trust policy

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn untrusted_loopback_pairs_like_a_lan_peer() {
    // Termux: Android has no per-app loopback isolation
    let n = node_with(false, |c| c.trust_loopback = false);
    assert!(!n.api.auth.loopback_trusted());
    let real = serve(&n.api, None).await; // real ConnectInfo, loopback socket
    let mock = serve(&n.api, Some("127.0.0.1:5000")).await;
    for port in [real, mock] {
        for path in ["/api/v1/status", "/api/v1/services", "/api/status", "/v1"] {
            get(port, path).problem(401, "unauthenticated");
        }
        assert!(matches!(get(port, "/health").status, 200 | 503));
        assert_eq!(get(port, "/").status, 200);
        let v = get(port, "/api/v1/auth/session").json();
        assert_eq!(v["loopback"], true);
        assert_eq!(v["loopback_trusted"], false);
        assert_eq!(v["paired"], false);
        assert!(v["device_id"].is_null());
    }
    // the phone's own browser pairs from loopback
    let code = pair_code(&n.api);
    let r = post_json(
        mock,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{code}"}}"#),
        &[],
    );
    assert_eq!(r.status, 200, "{}", r.body);
    let token = cookie_of(&r);
    let v = r.json();
    assert_eq!(
        (v["loopback"].clone(), v["paired"].clone()),
        (true.into(), true.into())
    );
    assert_eq!(v["device_id"], auth::companion_device_id(&token));
    let cookie = format!("s111={token}");
    for port in [real, mock] {
        let r = get_with(port, "/api/v1/status", &[("Cookie", &cookie)]);
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.json()["auth"]["loopback"], true);
        assert_eq!(
            get_with(port, "/api/status", &[("Cookie", &cookie)]).status,
            200
        );
        let v = get_with(port, "/api/v1/auth/session", &[("Cookie", &cookie)]).json();
        assert_eq!(v["paired"], true);
        assert_eq!(v["device_id"], auth::companion_device_id(&token));
    }
    // a paired loopback stream opens
    let c2 = cookie.clone();
    let sse = tokio::task::spawn_blocking(move || {
        sse_read(mock, &[("Cookie", &c2)], Duration::from_secs(3), |t| {
            t.contains("event: reset")
        })
    })
    .await
    .unwrap();
    assert!(sse.starts_with("HTTP/1.1 200"), "{sse}");
    // still loopback for the loopback-only field checks: not 403 loopback_only
    let r = request(
        mock,
        "PATCH",
        "/api/v1/settings",
        Some("127.0.0.1"),
        &[("Content-Type", "application/json"), ("Cookie", &cookie)],
        Some(r#"{"offer":"dismissed"}"#),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    // a LAN session cannot do that
    let lan = serve(&n.api, Some("192.168.1.50:4000")).await;
    let r = post_json(
        lan,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{code}"}}"#),
        &[],
    );
    let lan_cookie = format!("s111={}", cookie_of(&r));
    request(
        lan,
        "PATCH",
        "/api/v1/settings",
        Some("127.0.0.1"),
        &[
            ("Content-Type", "application/json"),
            ("Cookie", &lan_cookie),
        ],
        Some(r#"{"offer":"dismissed"}"#),
    )
    .problem(403, "loopback_only");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trusted_loopback_session_view() {
    // default policy (plain Linux): unchanged, loopback needs no session
    let n = node();
    assert!(n.api.auth.loopback_trusted());
    let port = serve(&n.api, Some("[::1]:5000")).await;
    assert_eq!(get(port, "/api/v1/status").status, 200);
    let v = get(port, "/api/v1/auth/session").json();
    assert_eq!(v["loopback"], true);
    assert_eq!(v["loopback_trusted"], true);
    assert!(v["device_id"].is_null());
    // even with a valid cookie a trusted loopback call names no companion
    let code = pair_code(&n.api);
    let r = post_json(
        port,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{code}"}}"#),
        &[],
    );
    assert!(r.json()["device_id"].is_null(), "{}", r.body);
    let cookie = format!("s111={}", cookie_of(&r));
    let v = get_with(port, "/api/v1/auth/session", &[("Cookie", &cookie)]).json();
    assert_eq!(v["paired"], true);
    assert!(v["device_id"].is_null());
    // the same session from a LAN address does
    let lan = serve(&n.api, Some("192.168.1.9:1")).await;
    let v = get_with(lan, "/api/v1/auth/session", &[("Cookie", &cookie)]).json();
    assert_eq!(v["loopback_trusted"], true);
    assert_eq!(
        v["device_id"],
        auth::companion_device_id(cookie.strip_prefix("s111=").unwrap())
    );
}

// ---------------------------------------------------------------- daemon bearer (Layer 5 §17)

/// `Authorization: Bearer <token>` header for `t`.
fn bearer(t: &auth::DaemonToken) -> String {
    format!("Bearer {}", t.as_str())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_bearer_is_loopback_only() {
    // Termux policy (loopback untrusted): the bearer is the agent's way in
    let n = node_with(false, |c| c.trust_loopback = false);
    let token = auth::DaemonToken::mint().unwrap();
    let other = auth::DaemonToken::mint().unwrap();
    let lo = serve(&n.api, None).await;
    let lan = serve(&n.api, Some("192.168.1.50:40000")).await;
    let good = bearer(&token);
    let wrong = bearer(&other);

    // no token minted this lifetime (no agent): every bearer is refused
    get_with(lo, "/api/v1/status", &[("Authorization", &good)]).problem(401, "unauthenticated");

    n.api.insert_ext(token.clone());
    // loopback without a credential: 401 as before (loopback trust not reopened)
    get(lo, "/api/v1/status").problem(401, "unauthenticated");
    // loopback + the daemon token: gated routes open, the event stream too
    for path in ["/api/v1/status", "/api/v1/settings", "/api/status"] {
        let r = get_with(lo, path, &[("Authorization", &good)]);
        assert_eq!(r.status, 200, "{path}: {}", r.body);
    }
    let sse = sse_read(
        lo,
        &[("Authorization", &good)],
        Duration::from_secs(3),
        |t| t.contains("event: reset"),
    );
    assert!(sse.starts_with("HTTP/1.1 200"), "{sse}");
    // the scheme is case-insensitive; the token is exact
    let lower = format!("bearer {}", token.as_str());
    assert_eq!(
        get_with(lo, "/api/v1/status", &[("Authorization", &lower)]).status,
        200
    );
    let upper = format!("Bearer {}", token.as_str().to_uppercase());
    get_with(lo, "/api/v1/status", &[("Authorization", &upper)]).problem(401, "unauthenticated");
    // wrong, empty or duplicated bearers from loopback: refused
    get_with(lo, "/api/v1/status", &[("Authorization", &wrong)]).problem(401, "unauthenticated");
    get_with(lo, "/api/v1/status", &[("Authorization", "Bearer ")]).problem(401, "unauthenticated");
    get_with(
        lo,
        "/api/v1/status",
        &[("Authorization", &good), ("Authorization", &good)],
    )
    .problem(401, "unauthenticated");
    // the bearer does not exempt a write from CSRF
    request(
        lo,
        "POST",
        "/api/v1/update/check",
        Some("127.0.0.1"),
        &[("Authorization", &good), ("Content-Type", "text/plain")],
        Some("{}"),
    )
    .problem(415, "bad_request");

    // a LAN peer with the right token: refused
    let r = get_with(lan, "/api/v1/status", &[("Authorization", &good)]);
    r.problem(401, "unauthenticated");
    assert!(
        !r.body.contains(token.as_str()),
        "the token is never echoed"
    );
    // ... even alongside a valid session cookie: a presented bearer is never
    // ignored, the cookie alone still works
    let code = pair_code(&n.api);
    let paired = post_json(
        lan,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{code}"}}"#),
        &[],
    );
    assert_eq!(paired.status, 200, "{}", paired.body);
    let cookie = format!("s111={}", cookie_of(&paired));
    get_with(
        lan,
        "/api/v1/status",
        &[("Cookie", &cookie), ("Authorization", &good)],
    )
    .problem(401, "unauthenticated");
    assert_eq!(
        get_with(lan, "/api/v1/status", &[("Cookie", &cookie)]).status,
        200
    );
    // the open auth routes are unaffected by a bearer
    assert_eq!(
        get_with(lan, "/api/v1/auth/session", &[("Authorization", &good)]).status,
        200
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemon_bearer_on_a_trusted_loopback_node() {
    // plain Linux (loopback trusted): no bearer needed on loopback, but a
    // presented one must be the daemon's; LAN peers are refused either way
    let n = node();
    let token = auth::DaemonToken::mint().unwrap();
    n.api.insert_ext(token.clone());
    let lo = serve(&n.api, None).await;
    let lan = serve(&n.api, Some("10.0.0.7:5000")).await;
    assert_eq!(get(lo, "/api/v1/status").status, 200);
    assert_eq!(
        get_with(lo, "/api/v1/status", &[("Authorization", &bearer(&token))]).status,
        200
    );
    let wrong = bearer(&auth::DaemonToken::mint().unwrap());
    get_with(lo, "/api/v1/status", &[("Authorization", &wrong)]).problem(401, "unauthenticated");
    // other schemes are not bearer credentials: loopback trust decides
    assert_eq!(
        get_with(lo, "/api/v1/status", &[("Authorization", "Basic YTpi")]).status,
        200
    );
    get_with(lan, "/api/v1/status", &[("Authorization", &bearer(&token))])
        .problem(401, "unauthenticated");
    // a v4-mapped loopback peer (::ffff:127.0.0.1) is loopback too
    let mapped = serve(&n.api, Some("[::ffff:127.0.0.1]:6000")).await;
    assert_eq!(
        get_with(
            mapped,
            "/api/v1/status",
            &[("Authorization", &bearer(&token))]
        )
        .status,
        200
    );
}

// ---------------------------------------------------------------- the global write gate

/// Every contract operation (`4-interface/ui/test/contract.gen.ts`): `(operationId,
/// method, path, bearer refused)`.
fn contract_ops() -> Vec<(String, String, String, bool)> {
    let path = format!(
        "{}/../../../4-interface/ui/test/contract.gen.ts",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(path).expect("contract.gen.ts");
    let marker = "export const operations: Record<string, ContractOperation> = ";
    let start = text.find(marker).expect("operations") + marker.len();
    let mut it =
        serde_json::Deserializer::from_str(&text[start..]).into_iter::<serde_json::Value>();
    let Some(Ok(serde_json::Value::Object(ops))) = it.next() else {
        panic!("contract digest operations");
    };
    ops.into_iter()
        .map(|(id, o)| {
            (
                id,
                o["method"].as_str().unwrap().to_string(),
                o["path"].as_str().unwrap().to_string(),
                o["bearerRefused"].as_bool().unwrap_or(false),
            )
        })
        .collect()
}

/// A contract path with plausible values for its parameters (route matching is by shape); a
/// parameter not named here stands as its own name.
fn concrete(path: &str) -> String {
    path.replace("{peer}", &"ab".repeat(32))
        .replace("{net}", "meshtastic")
        .replace("{conv}", "fc-1")
        .replace("{id}", "abcd1234")
        .replace("{node_id}", &"cd".repeat(32))
        .replace(['{', '*', '}'], "")
}

/// The GETs the contract marks `x-bearer: refused`: the one exception to "the bearer
/// reads every GET" the walk holds by name (`operationId`, path).
fn bearer_refused_gets() -> Vec<(String, String)> {
    contract_ops()
        .into_iter()
        .filter(|o| o.3 && o.1 == "GET")
        .map(|(id, _, path, _)| (id, path))
        .collect()
}

/// Contract operations 111d serves no route for (contract-only: `404` for everyone, so a
/// bearer reaches nothing there either). The Layer 7 writes are in the contract ahead of
/// their routes (`7-relay/TASKS.md` C1 before the D-rows; Layer 8's, `8-storage/TASKS.md` C1, likewise): the row that routes one removes
/// it from here, so the walk then holds it to the rule like every other write.
///
/// The list can only shrink ([`every_contract_operation_reaches_a_handler_of_its_own`]): an id that
/// is served, or that the contract does not have, fails there. That walk holds every method, so the
/// reads ahead of their routes are listed too (the first block).
const UNROUTED: &[&str] = &[
    // the reads of Layer 8 (D29, D43, D44) and Layer 9 (D22, D24, D33, D40) ahead of their routes
    "listDatasets",
    "listDatasetDrafts",
    "searchDatasets",
    "listTiles",
    "getTile",
    "headTile",
    "getRepairs",
    "listRepairIncidents",
    "getRepairIncident",
    "listRepairPlaybooks",
    "listRepairChanges",
    "listRepairFixes",
    "getRepairFix",
    // reserved: its own entry says 404 until flashing lands
    "flashDevice",
    // Layer 8 (`8-storage/TASKS.md` C1 before the D-rows): the row that routes one removes it
    "acceptUpdateWithoutCopy",
    "deleteStorageSetAside",
    "startEmptyStore",
    // Layer 8, part 2 (`8-storage/TASKS.md` C2 before the D-rows): the dataset writes and the component stop
    "checkDatasets",
    "fetchDataset",
    "removeDataset",
    "cancelDatasetJob",
    "resumeDatasetJob",
    "createDatasetDraft",
    "publishDatasets",
    "adoptDatasets",
    "stopBridgeComponent",
    // Layer 9 (`9-evolution/TASKS.md` C1 before D22): the incident dismissal; the row that routes it removes it
    "dismissRepairIncident",
    // Layer 9, part 2 (C2 before D24): the incident task
    "startRepairIncidentTask",
    // Layer 9, part 3 (C3 before D25 and D26): the Undo and the attempt's confirm, restore and dismissal
    "undoRepairChange",
    "confirmRepairAttempt",
    "restoreRepairAttempt",
    "dismissRepairAttempt",
    // Layer 9, part 4 (C4 before D35 and D36): the settings write and the send of a fix
    "patchRepairsSettings",
    "sendRepairFix",
    // Layer 9, part 5 (C5 before D47): the drafts routes, D47 removes them; the two downloads are GETs the bearer is refused
    "listRepairDrafts",
    "getRepairDraftMbox",
    "getRepairDraftPr",
    // the two other GETs the bearer is refused: D22 and D35 remove them
    "listRepairAudit",
    "getRepairsSettings",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_agent_bearer_is_refused_on_every_write_of_the_contract() {
    // Layer 6 §13 "One global rule" (D26 #2): no allowlist — identify, restarts,
    // proposal decisions, every Layer 5 and Layer 6 write, the open auth writes
    let n = node();
    let token = auth::DaemonToken::mint().unwrap();
    n.api.insert_ext(token.clone());
    n.api.insert_ext(common::state_service(&n.api.layout.root));
    let lo = serve(&n.api, None).await;
    let lan = serve(&n.api, Some("192.168.1.50:40000")).await;
    let good = bearer(&token);
    let code = pair_code(&n.api);
    let paired = post_json(
        lan,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{code}"}}"#),
        &[],
    );
    assert_eq!(paired.status, 200, "{}", paired.body);
    let cookie = format!("s111={}", cookie_of(&paired));
    let ops = contract_ops();
    let writes: Vec<_> = ops.iter().filter(|(_, m, _, _)| m != "GET").collect();
    assert!(
        writes.len() >= 37,
        "{} writes in the contract",
        writes.len()
    );
    for must in [
        "identifyDevice",
        "restartService",
        "decideProposal",
        "sendFanout",
        "createBridgeEdge",
        "enableBridgeComponent",
        "joinTransport",
        "patchTransportPosture",
    ] {
        assert!(writes.iter().any(|(id, _, _, _)| id == must), "{must}");
    }
    for (id, method, path, _) in &writes {
        let path = concrete(path);
        let with = |port: u16, extra: &[(&str, &str)]| {
            let mut h = vec![("Content-Type", "application/json")];
            h.extend_from_slice(extra);
            request(port, method, &path, Some("127.0.0.1"), &h, Some("{}"))
        };
        if UNROUTED.contains(&id.as_str()) {
            // no route, or a path that serves another method only: the gate answers there
            let r = with(lo, &[("Authorization", &good)]);
            assert!(matches!(r.status, 401 | 404), "{id}: {}", r.status);
            continue;
        }
        // the daemon's own token from loopback: refused on every write
        let r = with(lo, &[("Authorization", &good)]);
        r.problem(401, "unauthenticated");
        assert!(
            !r.body.contains(token.as_str()),
            "{id}: the token is never echoed"
        );
        // ... even beside a valid session cookie
        with(lan, &[("Authorization", &good), ("Cookie", &cookie)]).problem(401, "unauthenticated");
        // a person passes the gate: trusted loopback, and a paired session
        let r = with(lo, &[]);
        assert_ne!(r.status, 401, "{id} {method} {path} (loopback): {}", r.body);
        if id != "authLogout" {
            let r = with(lan, &[("Cookie", &cookie)]);
            assert_ne!(r.status, 401, "{id} {method} {path} (paired): {}", r.body);
        }
    }
    let refused = bearer_refused_gets();
    for must in [
        "getRepairDraftMbox",
        "getRepairDraftPr",
        "listRepairAudit",
        "getRepairsSettings",
    ] {
        assert!(refused.iter().any(|(id, _)| id == must), "{must}");
    }
    for (id, path) in &refused {
        let r = get_with(lo, &concrete(path), &[("Authorization", &good)]);
        // a refusal is right even while the id is still listed
        if !(r.status == 404 && UNROUTED.contains(&id.as_str())) {
            r.problem(401, "unauthenticated");
        }
    }
    // the bearer still reads every other GET (here: the routes that need no subsystem)
    for path in ["/api/v1/status", "/api/v1/settings", "/api/v1/proposals"] {
        let r = get_with(lo, path, &[("Authorization", &good)]);
        assert_eq!(r.status, 200, "{path}: {}", r.body);
    }
    // HEAD with a bearer is not a read to the gate (fail closed: only GET reads); a
    // method the route does not serve is refused either way, never served
    let r = request(
        lo,
        "HEAD",
        "/api/v1/status",
        Some("127.0.0.1"),
        &[("Authorization", &good)],
        None,
    );
    assert_eq!(r.status, 401, "HEAD");
    for method in ["OPTIONS", "PUT"] {
        let r = request(
            lo,
            method,
            "/api/v1/status",
            Some("127.0.0.1"),
            &[
                ("Authorization", &good),
                ("Content-Type", "application/json"),
            ],
            None,
        );
        assert!(matches!(r.status, 401 | 405), "{method}: {}", r.status);
    }
}

// ---------------------------------------------------------------- loopback trust and the Host

/// A name a LAN neighbour can answer for over mDNS, resolved to 127.0.0.1 (DNS
/// rebinding): the page is same-origin with the dashboard and its requests come
/// from a loopback peer. §11: it gets no more than a LAN visitor does, and with
/// LAN sharing off the node has no `.local` name to accept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rebound_mdns_name_gets_no_loopback_trust() {
    let on = node_with(true, |_| {});
    on.api
        .set_own_addrs(vec!["192.168.1.5".parse::<IpAddr>().unwrap()]);
    let port = serve(&on.api, None).await;
    let json = ("Content-Type", "application/json");
    let lan_patch = r#"{"lan_enabled":false}"#;
    for h in ["111-7.local", "111.local", "192.168.1.5"] {
        let host = format!("{h}:{port}");
        let origin = format!("http://{host}");
        let post = [json, ("Origin", origin.as_str())];
        for path in ["/api/v1/status", "/api/v1/events", "/api/status", "/v1"] {
            request(port, "GET", path, Some(&host), &[], None).problem(401, "unauthenticated");
        }
        let patch = |headers: &[(&str, &str)]| {
            let p = "/api/v1/settings";
            request(port, "PATCH", p, Some(&host), headers, Some(lan_patch))
        };
        patch(&post).problem(401, "unauthenticated");
        let r = request(port, "GET", "/api/v1/auth/session", Some(&host), &[], None);
        assert_eq!(r.json()["loopback"], false, "{h}: {}", r.body);

        // paired under that name: a LAN visitor, so the loopback-only rules hold
        let code = format!(r#"{{"code":"{}"}}"#, pair_code(&on.api));
        let r = request(
            port,
            "POST",
            "/api/v1/auth/pair",
            Some(&host),
            &post,
            Some(&code),
        );
        assert_eq!(r.status, 200, "{h}: {}", r.body);
        assert_eq!(r.json()["loopback"], false, "{h}");
        assert!(r.json()["device_id"].is_string(), "{h}: {}", r.body);
        let cookie = format!("s111={}", cookie_of(&r));
        let paired = [post[0], post[1], ("Cookie", cookie.as_str())];
        let r = request(port, "GET", "/api/v1/status", Some(&host), &paired, None);
        assert_eq!(r.status, 200, "{h}: {}", r.body);
        assert_eq!(r.json()["auth"]["loopback"], false, "{h}");
        patch(&paired).problem(403, "loopback_only");
        for (method, path) in [
            ("PATCH", "/api/v1/fabric/settings"),
            ("POST", "/api/v1/fabric/hub/offer"),
            ("DELETE", "/api/v1/fabric/hub/offer"),
            ("POST", "/api/v1/relay/pair/offer"),
            ("POST", "/api/v1/relay/pair"),
            ("DELETE", "/api/v1/relay/paired/00"),
            ("PATCH", "/api/v1/storage/settings"),
        ] {
            let r = request(port, method, path, Some(&host), &paired, Some("{}"));
            assert_eq!(r.status, 403, "{h} {method} {path}: {}", r.body);
            r.problem(403, "loopback_only");
        }
    }
    // the daemon token is for the agent's loopback URL only
    let token = auth::DaemonToken::mint().unwrap();
    let b = bearer(&token);
    on.api.insert_ext(token);
    let b = [("Authorization", b.as_str())];
    let status = |h: &str| request(port, "GET", "/api/v1/status", Some(h), &b, None);
    status("111-7.local").problem(401, "unauthenticated");
    assert_eq!(status("127.0.0.1").status, 200);

    // the names that never leave the machine keep the trust, on any port (an
    // `ssh -L` forward shows the browser its own)
    for h in ["127.0.0.1", "127.0.0.1:8080", "[::1]:11180"] {
        let r = request(port, "GET", "/api/v1/status", Some(h), &[], None);
        assert_eq!(r.status, 200, "{h}: {}", r.body);
        assert_eq!(r.json()["auth"]["loopback"], true, "{h}");
    }
    let r = request(
        port,
        "GET",
        "/api/status",
        Some("localhost:11180"),
        &[],
        None,
    );
    assert_eq!(r.status, 200, "{}", r.body);
    // no Host, or two of them: nothing says which name was asked for
    request(port, "GET", "/api/v1/status", None, &[], None).problem(401, "unauthenticated");
    let two = [("Host", "111-7.local")];
    let r = request(port, "GET", "/api/v1/status", Some("127.0.0.1"), &two, None);
    r.problem(401, "unauthenticated");

    // LAN sharing off: the node announces no `.local` name
    let off = node();
    let port = serve(&off.api, None).await;
    for h in ["111.local", "111-7.local:11180"] {
        request(port, "GET", "/", Some(h), &[], None).problem(400, "bad_request");
        request(port, "GET", "/api/v1/status", Some(h), &[], None).problem(400, "bad_request");
    }
}

/// The same attack over unicast DNS: a resolver that does not know `*.localhost`
/// (glibc with `hosts: files dns`) asks the network for `111.localhost`. The name
/// is sent on to `127.0.0.1`, another origin than the page's, and earns nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rebound_111_localhost_gets_no_loopback_trust() {
    let n = node();
    let token = auth::DaemonToken::mint().unwrap();
    let b = bearer(&token);
    n.api.insert_ext(token);
    let port = serve(&n.api, None).await;
    for (h, at) in [
        ("111.localhost", "http://127.0.0.1"),
        ("111.localhost:11180", "http://127.0.0.1:11180"),
        ("111.LOCALHOST.:8080", "http://127.0.0.1:8080"),
    ] {
        let origin = format!("http://{h}");
        for (method, path, body) in [
            ("GET", "/", None),
            ("GET", "/v1", None),
            ("GET", "/api/status", None),
            ("GET", "/api/v1/status?x=1", None),
            ("GET", "/api/v1/events", None),
            ("PATCH", "/api/v1/settings", Some(r#"{"lan_enabled":true}"#)),
            ("POST", "/api/v1/relay/pair/offer", Some("{}")),
        ] {
            let headers = [
                ("Content-Type", "application/json"),
                ("Origin", origin.as_str()),
                ("Authorization", b.as_str()),
            ];
            // as a page, then as the agent's bearer
            for hs in [&headers[..2], &headers[..]] {
                let r = request(port, method, path, Some(h), hs, body);
                assert_eq!(r.status, 308, "{h} {method} {path}: {}", r.body);
                assert_eq!(r.header("location"), Some(format!("{at}{path}").as_str()));
                assert!(r.body.is_empty(), "{h} {path}: {}", r.body);
            }
        }
        // no session behind it: still answered in place
        let r = request(port, "GET", "/health", Some(h), &[], None);
        assert!(matches!(r.status, 200 | 503), "{h}: {}", r.status);
    }
    // the check itself does not rest on the redirect
    let on_node = |h: &'static str| {
        let mut ext = axum::http::Extensions::new();
        ext.insert(MockConnectInfo::<SocketAddr>(
            "127.0.0.1:5000".parse().unwrap(),
        ));
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("host", h.parse().unwrap());
        auth::on_node(&headers, &ext)
    };
    assert!(!on_node("111.localhost") && !on_node("111.localhost:11180"));
    assert!(on_node("127.0.0.1:11180") && on_node("[::1]") && on_node("localhost"));
}

// ---------------------------------------------------------------- the contract's routes, both directions (N1)

/// One operation as `4-interface/api/openapi.yaml` writes it; `text` is its whole entry.
struct YamlOp {
    id: String,
    method: String,
    path: String,
    text: String,
}

/// Every operation of the contract itself, HEAD included (the digest leaves HEAD out). Read by the
/// file's own layout: paths at two spaces, methods at four, `operationId` at six; a key this reader
/// does not know panics, so a change of layout is never read as fewer operations.
fn yaml_ops() -> Vec<YamlOp> {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../4-interface/api/openapi.yaml"
    );
    let text = std::fs::read_to_string(file).expect("openapi.yaml");
    let (mut ops, mut path) = (Vec::<YamlOp>::new(), "");
    for line in text.lines().skip_while(|l| *l != "paths:").skip(1) {
        let key = line.trim_start();
        match line.len() - key.len() {
            _ if key.is_empty() || key.starts_with('#') => {}
            0 => break,
            2 => path = key.strip_suffix(':').expect("a path key"),
            4 => {
                let method = key.strip_suffix(':').expect("a method key");
                assert!(
                    ["get", "head", "post", "put", "patch", "delete"].contains(&method),
                    "{path}: {key}"
                );
                ops.push(YamlOp {
                    id: String::new(),
                    method: method.to_uppercase(),
                    path: path.to_string(),
                    text: String::new(),
                });
            }
            _ => {
                let op = ops.last_mut().expect("an operation");
                if let Some(id) = line.strip_prefix("      operationId: ") {
                    op.id = id.trim().to_string();
                }
                op.text.push_str(key);
                op.text.push('\n');
            }
        }
    }
    assert!(ops.iter().all(|o| !o.id.is_empty()), "an operationId each");
    ops
}

/// A path with its parameters unnamed: the router and the contract may name one differently.
fn shape(path: &str) -> String {
    let seg = |s: &str| if s.starts_with('{') { "{}" } else { s }.to_string();
    path.split('/').map(seg).collect::<Vec<_>>().join("/")
}

/// The header [`traced`] answers with.
const MATCHED: &str = "x-matched-route";

/// An app under a layer of this test: each answer names the pattern axum's router matched
/// (`MatchedPath`, set by the router itself before any handler or gate runs). A handler's own `404`
/// thus carries its route, and an unknown API path carries the catch-all's, `/api/{*rest}`.
fn traced(app: axum::Router) -> axum::Router {
    async fn name_route(req: Request, next: Next) -> Response {
        let route = req.extensions().get::<MatchedPath>().cloned();
        let mut r = next.run(req).await;
        if let Some(v) = route.and_then(|m| HeaderValue::from_str(m.as_str()).ok()) {
            r.headers_mut().insert(MATCHED, v);
        }
        r
    }
    app.layer(middleware::from_fn(name_route))
}

/// The pattern whose handler has the request, `None` where the router's own fallback answered: no
/// pattern, or a pattern without that method. axum writes `Allow` on the second one's answer only
/// (`MethodRouter`), and no handler under `/api` writes it, so a handler's own `405` has none. A
/// method that only a route's own `.fallback(handler)` serves is thus not served here: an operation
/// needs its method on the route ([`served`] shows that fallback as `ANY`).
fn handled_by(r: &Resp) -> Option<&str> {
    r.header(MATCHED).filter(|_| r.header("allow").is_none())
}

/// A request to `path` with the headers and the body a write needs.
fn probe(port: u16, method: &str, path: &str, host: &str, headers: &[(&str, &str)]) -> Resp {
    if matches!(method, "GET" | "HEAD" | "OPTIONS") {
        return request_head(port, method, path, host, headers, None);
    }
    let mut h = headers.to_vec();
    if !h.iter().any(|(k, _)| *k == "Content-Type") {
        h.push(("Content-Type", "application/json"));
    }
    request_head(port, method, path, host, &h, Some("{}"))
}

/// Every `(pattern, method)` the app serves. The patterns are the router's own listing (axum's
/// `Debug` of it: `paths: {RouteId(1): "/", …}`), so a route merged from any module under any
/// spelling is here; the methods are the `Allow` the router answers an `OPTIONS` with (no route
/// serves that method). `ANY` is a route for every method, or a handler that has every method the
/// route does not name (`.fallback(handler)` on the route or on the router): `Allow` is silent on
/// that one, the listing is not. HEAD is left out where GET is served: axum answers it with the GET
/// handler.
///
/// What this cannot see: what one handler tells apart behind a wildcard (the UI's `/{*path}`), and
/// the listeners that are not this app (each panel's own).
async fn served(app: axum::Router) -> BTreeSet<(String, String)> {
    let app = traced(app);
    let listing = format!("{app:?}");
    // the ids of the router's fallback are its own: they start at 1 again
    let (routes, rest) = listing
        .split_once(", fallback_router: ")
        .expect("axum's listing of a Router");
    let entries = || routes.split("RouteId(").filter_map(|s| s.split_once("): "));
    let patterns: Vec<(&str, &str)> = entries()
        .filter_map(|(id, e)| Some((id, e.strip_prefix('"')?.split_once('"')?.0)))
        .filter(|(_, p)| !p.contains("__private__axum"))
        .collect();
    let mut out: BTreeSet<(String, String)> = entries()
        .filter(|(_, e)| e.contains("fallback: ") && !e.contains("fallback: Default("))
        .filter_map(|(id, _)| patterns.iter().find(|(of, _)| *of == id))
        .map(|(_, pattern)| (pattern.to_string(), "ANY".to_string()))
        .collect();
    if !rest.contains("default_fallback: true") {
        out.insert(("the router's fallback".to_string(), "ANY".to_string()));
    }
    let port = serve_app(app, None).await;
    for (_, pattern) in patterns {
        let r = probe(port, "OPTIONS", &concrete(pattern), "127.0.0.1", &[]);
        assert_eq!(r.header(MATCHED), Some(pattern), "a path of its own");
        let allow = r.header("allow").unwrap_or("ANY").to_string();
        let methods: Vec<&str> = allow.split(',').collect();
        for m in &methods {
            if *m != "HEAD" || !methods.contains(&"GET") {
                out.insert((pattern.to_string(), m.to_string()));
            }
        }
    }
    out
}

/// `r` is the gate's own refusal, by its words: a handler can answer the same status itself (`Json`'s
/// `415`, a `400` to `{}`) and would pass for the gate it is not behind.
fn gate_said(r: &Resp, status: u16, words: &str) -> bool {
    r.status == status && r.body.contains(words)
}

/// The checks every route has (`api/README.md` "Auth") that did not refuse here: a foreign Host and,
/// on a write, a body that is not JSON and a foreign Origin.
fn missing_gates(port: u16, method: &str, path: &str) -> Vec<String> {
    let own = "127.0.0.1";
    let mut asks = vec![(
        "a foreign Host",
        "evil.example",
        vec![],
        400,
        "refused Host header",
    )];
    if method != "GET" {
        asks.extend([
            (
                "a body that is not JSON",
                own,
                vec![("Content-Type", "text/plain")],
                415,
                "mutating requests must be application/json",
            ),
            (
                "a foreign Origin",
                own,
                vec![("Origin", "http://evil.example")],
                403,
                "cross-origin request refused",
            ),
        ]);
    }
    asks.into_iter()
        .filter_map(|(what, host, headers, status, words)| {
            let r = probe(port, method, path, host, &headers);
            (!gate_said(&r, status, words)).then(|| format!("{what}: {}", r.status))
        })
        .collect()
}

/// What 111d serves outside the contract, whose scope is `/api/v1`: `(pattern, method, open,
/// reason)`, `open` a route that answers without a session (`api/README.md` "Not gated").
const OUTSIDE_THE_CONTRACT: &[(&str, &str, bool, &str)] = &[
    (
        "/",
        "GET",
        true,
        "the UI: a visitor needs it to reach /pair",
    ),
    ("/{*path}", "GET", true, "the UI's other files"),
    ("/health", "GET", true, "Layer 1's liveness, booleans only"),
    ("/v1", "GET", false, "Layer 1's minimal page"),
    ("/api/status", "GET", false, "Layer 1's status seam"),
    ("/api/{*rest}", "ANY", true, "the 404 of an unknown route"),
    (
        "/origin/v1/channel-111-stable.toml",
        "GET",
        true,
        "Layer 7 §9.1: the hub's update files, 404 unless it serves them",
    ),
    (
        "/origin/v1/channel-111-stable.toml.minisig",
        "GET",
        true,
        "as above",
    ),
    ("/origin/v1/blob/{sha256}", "GET", true, "as above"),
];

/// The contract's own open routes (`api/README.md` "Not gated"): how a visitor pairs.
const OPEN_OPS: &[&str] = &["authSession", "authPair", "authLogout"];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_contract_operation_reaches_a_handler_of_its_own() {
    let ops = yaml_ops();
    let mut wrong = Vec::new();
    // the digest the other walks read is this contract's (it holds no HEAD)
    let digest: BTreeSet<_> = contract_ops()
        .into_iter()
        .map(|(id, method, path, _)| (id, method, path))
        .collect();
    let yaml: BTreeSet<_> = ops
        .iter()
        .filter(|o| o.method != "HEAD")
        .map(|o| (o.id.clone(), o.method.clone(), o.path.clone()))
        .collect();
    for (id, ..) in digest.symmetric_difference(&yaml) {
        wrong.push(format!(
            "{id}: contract.gen.ts is not openapi.yaml's digest (run `pnpm gen:types`)"
        ));
    }

    let n = node();
    n.api.insert_ext(common::state_service(&n.api.layout.root));
    let port = serve_app(traced(routes::app(Arc::clone(&n.api))), None).await;
    for o in &ops {
        let r = probe(port, &o.method, &concrete(&o.path), "127.0.0.1", &[]);
        let handled = handled_by(&r).is_some_and(|p| shape(p) == shape(&o.path));
        let seen = format!(
            "{} {} {}: {} from {}",
            o.id,
            o.method,
            o.path,
            r.status,
            handled_by(&r).unwrap_or("the router's fallback")
        );
        match (UNROUTED.contains(&o.id.as_str()), handled) {
            (true, true) => wrong.push(format!("{seen}: served now, take it out of UNROUTED")),
            (false, false) => wrong.push(format!("{seen}: in the contract and not served")),
            // the gates pass trusted loopback, and `not_built`'s 501 is no handler of its own
            (false, true) if matches!(r.status, 401 | 415 | 501) => {
                wrong.push(format!("{seen}: refused before a handler"))
            }
            _ => {}
        }
    }
    for (i, id) in UNROUTED.iter().enumerate() {
        if !ops.iter().any(|o| o.id == *id) || UNROUTED[..i].contains(id) {
            wrong.push(format!(
                "UNROUTED {id}: not in the contract, or listed twice"
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_served_route_is_in_the_contract() {
    let n = node();
    let served = served(routes::app(Arc::clone(&n.api))).await;
    let ops = yaml_ops();
    let mut wrong = Vec::new();
    for (pattern, method) in &served {
        let documented = ops
            .iter()
            .any(|o| o.method == *method && shape(&o.path) == shape(pattern));
        let named = OUTSIDE_THE_CONTRACT
            .iter()
            .any(|(p, m, ..)| p == pattern && m == method);
        if documented == named {
            wrong.push(format!(
                "{method} {pattern}: served, and in neither or both of the contract and OUTSIDE_THE_CONTRACT"
            ));
        }
    }
    for (pattern, method, _, reason) in OUTSIDE_THE_CONTRACT {
        if !served.contains(&(pattern.to_string(), method.to_string())) {
            wrong.push(format!(
                "OUTSIDE_THE_CONTRACT {method} {pattern} ({reason}): not served"
            ));
        }
    }
    // the listing is not blind: it holds every operation the other direction reached
    for o in ops.iter().filter(|o| o.method != "HEAD") {
        if !UNROUTED.contains(&o.id.as_str())
            && !served
                .iter()
                .any(|(p, m)| *m == o.method && shape(p) == shape(&o.path))
        {
            wrong.push(format!(
                "{} {} {}: not in the router's listing",
                o.id, o.method, o.path
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_served_route_keeps_the_checks_the_contract_states() {
    // held over what is served, not over a list: a route added later is held to it
    let n = node();
    n.api.insert_ext(common::state_service(&n.api.layout.root));
    let lo = serve(&n.api, None).await;
    let lan = serve(&n.api, Some("192.168.1.50:40000")).await;
    // Termux policy: a loopback peer pairs like a LAN peer
    let phone = node_with(false, |c| c.trust_loopback = false);
    let untrusted = serve(&phone.api, None).await;
    let ops = yaml_ops();
    let op_of = |pattern: &str, method: &str| {
        ops.iter()
            .find(|o| o.method == method && shape(&o.path) == shape(pattern))
    };
    let host = "127.0.0.1";
    let mut wrong = Vec::new();
    for (pattern, method) in &served(routes::app(Arc::clone(&n.api))).await {
        let path = concrete(pattern);
        // no contract entry is an `ANY`: a person named it in OUTSIDE_THE_CONTRACT, and it is asked as a GET
        let any = if method == "ANY" { "GET" } else { method };
        let open = match op_of(pattern, method) {
            Some(o) => OPEN_OPS.contains(&o.id.as_str()),
            None => OUTSIDE_THE_CONTRACT
                .iter()
                .any(|(p, m, open, _)| p == pattern && m == method && *open),
        };
        for (who, port) in [
            ("a LAN peer", lan),
            ("an untrusted loopback peer", untrusted),
        ] {
            let r = probe(port, any, &path, host, &[]);
            if gate_said(&r, 401, "Run `111 dashboard` on the node") == open {
                let what = format!("{who} without a session: {}", r.status);
                wrong.push(format!("{method} {pattern}: {what}"));
            }
        }
        for what in missing_gates(lo, any, &path) {
            wrong.push(format!("{method} {pattern}: {what}"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));

    // a whole route the contract keeps to loopback refuses a paired browser on the LAN, and no other
    // does. Whole routes only: a refusal that hangs on the body or on what the node holds (the
    // settings' `lan_enabled`, a loopback-only panel's ticket) is its own module's test
    let code = pair_code(&n.api);
    let paired = post_json(
        lan,
        "/api/v1/auth/pair",
        &format!(r#"{{"code":"{code}"}}"#),
        &[],
    );
    let cookie = format!("s111={}", cookie_of(&paired));
    let states: BTreeSet<&str> = ops
        .iter()
        .filter(|o| !UNROUTED.contains(&o.id.as_str()))
        .filter(|o| o.text.contains("Loopback-only") || o.text.contains("Loopback only"))
        .map(|o| o.id.as_str())
        .collect();
    assert!(states.contains("patchStorageSettings") && states.contains("pairRelayHub"));
    let writes = ops
        .iter()
        .filter(|o| !matches!(o.method.as_str(), "GET" | "HEAD") && o.id != "authLogout")
        .filter(|o| !UNROUTED.contains(&o.id.as_str()));
    let mut refuses = BTreeSet::new();
    for o in writes {
        let r = request(
            lan,
            &o.method,
            &concrete(&o.path),
            Some(host),
            &[("Content-Type", "application/json"), ("Cookie", &cookie)],
            Some("{}"),
        );
        if r.status == 403 && r.json()["code"] == "loopback_only" {
            refuses.insert(o.id.as_str());
        }
    }
    assert_eq!(
        refuses, states,
        "left: what refuses a paired LAN browser; right: what the contract calls Loopback-only"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_walks_are_not_taken_in_by_a_handlers_own_answers() {
    // no gate at all, and a handler whose own answers have the gates' statuses
    async fn write(_: axum::Json<serde_json::Value>) -> axum::http::StatusCode {
        axum::http::StatusCode::BAD_REQUEST
    }
    let app = || {
        axum::Router::new()
            .route("/api/v1/open", axum::routing::post(write))
            .route(
                "/api/v1/hidden",
                axum::routing::get(|| async {}).fallback(write),
            )
    };
    let port = serve_app(app(), None).await;
    assert_eq!(
        missing_gates(port, "POST", "/api/v1/open"),
        [
            "a foreign Host: 400",
            "a body that is not JSON: 415",
            "a foreign Origin: 400"
        ]
    );
    // a write behind a fallback is listed: the route's own, and the router's
    let listed = |of: &[(&str, &str)]| -> BTreeSet<(String, String)> {
        of.iter()
            .map(|(p, m)| (p.to_string(), m.to_string()))
            .collect()
    };
    let mut own = vec![
        ("/api/v1/hidden", "ANY"),
        ("/api/v1/hidden", "GET"),
        ("/api/v1/open", "POST"),
    ];
    assert_eq!(served(app()).await, listed(&own));
    own.push(("the router's fallback", "ANY"));
    assert_eq!(served(app().fallback(write)).await, listed(&own));
}
