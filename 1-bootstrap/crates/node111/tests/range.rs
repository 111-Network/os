//! Layer 8 row D22 (`os/8-storage/README.md` §7.1; §22 D10; §18.2 G15 (3)'s Range half): the
//! Range arm, one byte range of a file over real loopback sockets.
//!
//! - 206 with `Content-Range` for `bytes=a-b`, `bytes=a-` and `bytes=-n`, the exact bytes;
//!   `Accept-Ranges: bytes` on every 200 and 206; `Content-Length` always, never compressed,
//!   never chunked; HEAD answers the same head and no body;
//! - 416 with `Content-Range: bytes */size` for a range past the end, for two or more ranges and
//!   for what is no range, with the caller's body: problem+json `range_not_satisfiable`
//!   (`/api/v1`, a panel listener) or none (`/origin/v1/`);
//! - an `If-Range` mismatch serves 200 and the whole file, even when the range is refused;
//!   `If-None-Match` still answers 304 first;
//! - a file replaced while it is served keeps the bytes of the version its tag names; one that
//!   shrinks ends the connection short of its `Content-Length`;
//! - through a real panel listener: ranges, the 416 body, GET and HEAD only, no path out of the
//!   bundle, and the 64 MiB cap, which the arm itself does not have.
//!
//! The origin's blob route and the tiles route are rows D27 and D44; [`Plain`] stands for their
//! side of the call (an opened file, a content type, the 416 body they choose).

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use node111::daemon::dashboard::{routes, serve_listener, ApiConfig, ApiState, DashboardState};
use node111::daemon::panels::static_files::{serve_ranged, RangeRefusal, CHUNK, MAX_FILE_BYTES};
use node111::daemon::panels::{manifest, PanelHost, PanelsConfig, ShimRegistry};
use node111::daemon::services::ServiceId;
use node111::daemon::DaemonLayout;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

// ---------------------------------------------------------------- http

struct Reply {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    /// §7.1 (4): a length, no coding and no chunks.
    fn plain(&self) -> &Self {
        assert!(self.header("content-length").is_some(), "{}", self.head);
        assert_eq!(self.header("content-encoding"), None, "{}", self.head);
        assert_eq!(self.header("transfer-encoding"), None, "{}", self.head);
        self
    }

    fn refused(&self, size: u64) -> &Self {
        assert_eq!(self.status, 416, "{}", self.head);
        let all = format!("bytes */{size}");
        assert_eq!(self.header("content-range"), Some(all.as_str()));
        self.plain()
    }

    fn problem(&self) {
        let ctype = self.header("content-type");
        assert_eq!(ctype, Some("application/problem+json"), "{}", self.head);
        let v: serde_json::Value = serde_json::from_slice(&self.body).unwrap();
        assert_eq!(v["code"], "range_not_satisfiable");
        assert_eq!(v["status"], 416);
    }
}

/// The connection after the request was written.
fn open(port: u16, method: &str, path: &str, headers: &[(&str, &str)]) -> TcpStream {
    let mut conn = TcpStream::connect(("127.0.0.1", port)).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    req.push_str("Accept-Encoding: gzip, br, zstd\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    conn.write_all(req.as_bytes()).unwrap();
    conn
}

/// Read to the end of the connection (a reset ends it too).
fn finish(mut conn: TcpStream, mut raw: Vec<u8>) -> Reply {
    let mut buf = vec![0u8; CHUNK];
    while let Ok(n @ 1..) = conn.read(&mut buf) {
        raw.extend_from_slice(&buf[..n]);
    }
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n");
    let split = split.expect("a response head");
    let head = String::from_utf8(raw[..split].to_vec()).unwrap();
    Reply {
        status: head.split(' ').nth(1).unwrap().parse().unwrap(),
        head,
        body: raw.split_off(split + 4),
    }
}

fn send(port: u16, method: &str, path: &str, headers: &[(&str, &str)]) -> Reply {
    finish(open(port, method, path, headers), Vec::new())
}

// ---------------------------------------------------------------- the callers

/// A route over the arm, as the origin's and the tiles' routes call it.
#[derive(Clone)]
struct Plain {
    path: PathBuf,
    refusal: RangeRefusal,
}

async fn plain(State(p): State<Plain>, headers: axum::http::HeaderMap) -> Response {
    let Ok(file) = tokio::fs::File::open(&p.path).await else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    let meta = file.metadata().await.unwrap();
    serve_ranged(file, &meta, "application/octet-stream", &headers, p.refusal).await
}

/// `path` served at `/f` with `refusal`; the port.
async fn serve_plain(path: &Path, refusal: RangeRefusal) -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await;
    let listener = listener.unwrap();
    let port = listener.local_addr().unwrap().port();
    let path = path.to_path_buf();
    let app = axum::Router::new()
        .route("/f", axum::routing::get(plain))
        .with_state(Plain { path, refusal });
    tokio::spawn(async move { axum::serve(listener, app).await });
    port
}

struct PanelFx {
    port: u16,
    cookie: String,
    bundle: PathBuf,
    _api: Arc<ApiState>,
    _dir: tempfile::TempDir,
}

/// The shipped Meshtastic declaration without its shim, its bundle in a temp root, on a real
/// panel listener with an open session.
async fn panel() -> PanelFx {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("state")).unwrap();
    let bundle = dir.path().join("current/panels/meshtastic-web");
    std::fs::create_dir_all(bundle.join("assets")).unwrap();
    std::fs::write(bundle.join("index.html"), "<!doctype html>root").unwrap();
    let layout = DaemonLayout {
        root: dir.path().to_path_buf(),
        etc: dir.path().join("etc"),
    };
    let mut cfg = ApiConfig::new(layout.clone(), false);
    cfg.trust_loopback = true;
    let state = Arc::new(RwLock::new(DashboardState::new("2026.10.14")));
    let api = ApiState::new(state, cfg);
    let shipped = manifest::embedded()
        .into_iter()
        .find(|(n, _)| n == "meshtastic.toml");
    let text = String::from_utf8(shipped.unwrap().1).unwrap();
    let text: Vec<&str> = text.lines().filter(|l| !l.starts_with("shim")).collect();
    let text = text.join("\n");
    // the slot is a free-port guess another test may bind first: then a fresh one
    let mut tries = 0;
    let port = loop {
        tries += 1;
        assert!(tries < 20, "no bindable panel port");
        let guess = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = guess.local_addr().unwrap().port();
        drop(guess);
        let mut c = PanelsConfig::new(&layout);
        c.ports = port..=port;
        c.proc_net = layout.root.join("no-proc-net");
        c.force_loopback = true;
        let decl = vec![("meshtastic.toml".into(), text.clone().into_bytes())];
        let host = Arc::new(PanelHost::new(c, decl, &ShimRegistry::new(), false));
        assert_eq!(host.registered().len(), 1, "the declaration registers");
        api.insert_ext(Arc::clone(&host));
        host.reconcile(&api, Some(&|id| id == ServiceId::Meshtastic))
            .await;
        let bound = host.bound_addrs(ServiceId::Meshtastic);
        if bound.iter().any(|a| a.is_ipv4() && a.port() == port) {
            break port;
        }
        host.reconcile(&api, Some(&|_| false)).await;
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await;
    let listener = listener.unwrap();
    let dash = listener.local_addr().unwrap().port();
    tokio::spawn(serve_listener(listener, routes::app(Arc::clone(&api))));
    // ticket → cookie (Layer 5 §13)
    let json = [("Content-Type", "application/json")];
    let r = send(dash, "POST", "/api/v1/panels/meshtastic/session", &json);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    let url = v["url"].as_str().unwrap();
    let r = send(port, "GET", &url[url.find("/?").unwrap()..], &[]);
    assert_eq!(r.status, 303, "{}", r.head);
    let cookie = r.header("set-cookie").unwrap();
    PanelFx {
        port,
        cookie: cookie.split(';').next().unwrap().to_string(),
        bundle,
        _api: api,
        _dir: dir,
    }
}

/// `n` bytes with no period a chunk or a block shares.
fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

// ---------------------------------------------------------------- the arm

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_range_is_served_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    let data = pattern(CHUNK * 3 + 17);
    let size = data.len();
    std::fs::write(&path, &data).unwrap();
    let port = serve_plain(&path, RangeRefusal::Empty).await;
    for (range, first, last) in [
        ("bytes=0-0".to_string(), 0, 0),
        ("bytes=10-19".into(), 10, 19),
        // across a chunk's edge, and longer than a chunk
        (
            format!("bytes={}-{}", CHUNK - 3, CHUNK * 2 + 5),
            CHUNK - 3,
            CHUNK * 2 + 5,
        ),
        (format!("bytes={CHUNK}-"), CHUNK, size - 1),
        ("bytes=0-".into(), 0, size - 1),
        ("bytes=-17".into(), size - 17, size - 1),
        (format!("bytes=-{}", size + 9), 0, size - 1),
        ("bytes=5-99999999999999999999999".into(), 5, size - 1),
    ] {
        for method in ["GET", "HEAD"] {
            let r = send(port, method, "/f", &[("Range", &range)]);
            assert_eq!(r.status, 206, "{method} {range}: {}", r.head);
            r.plain();
            assert_eq!(r.header("accept-ranges"), Some("bytes"));
            let named = format!("bytes {first}-{last}/{size}");
            assert_eq!(r.header("content-range"), Some(named.as_str()), "{range}");
            let len = (last - first + 1).to_string();
            assert_eq!(r.header("content-length"), Some(len.as_str()), "{range}");
            assert_eq!(r.header("content-type"), Some("application/octet-stream"));
            assert!(r.header("etag").is_some());
            let want: &[u8] = if method == "GET" {
                &data[first..=last]
            } else {
                b""
            };
            assert!(r.body == want, "{method} {range}: the bytes");
        }
    }
    // no range, and a unit we do not know: the whole file
    for headers in [&[][..], &[("Range", "items=0-1")]] {
        for method in ["GET", "HEAD"] {
            let r = send(port, method, "/f", headers);
            assert_eq!(r.status, 200, "{}", r.head);
            r.plain();
            assert_eq!(r.header("accept-ranges"), Some("bytes"));
            assert_eq!(r.header("content-range"), None);
            assert_eq!(r.header("content-length"), Some(size.to_string().as_str()));
            let want: &[u8] = if method == "GET" { &data } else { b"" };
            assert!(r.body == want, "{method}: the whole file");
        }
    }
    // the last byte of an empty file is no byte; its first is past the end
    std::fs::write(&path, b"").unwrap();
    let r = send(port, "GET", "/f", &[("Range", "bytes=-1")]);
    assert_eq!(
        (r.status, r.plain().header("content-length")),
        (200, Some("0"))
    );
    send(port, "GET", "/f", &[("Range", "bytes=0-")]).refused(0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_range_carries_the_callers_body() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    std::fs::write(&path, pattern(100)).unwrap();
    let empty = serve_plain(&path, RangeRefusal::Empty).await;
    let problem = serve_plain(&path, RangeRefusal::Problem).await;
    let many = format!("bytes=0-0{}", ",2-3".repeat(1000));
    for range in [
        "bytes=100-",
        "bytes=100-200",
        "bytes=99999999999999999999-",
        "bytes=-0",
        // two or more: never a multipart body (§22 D10)
        "bytes=0-1,4-5",
        "bytes=0-1, 100-",
        &many,
        // no range at all
        "bytes=9-3",
        "bytes=",
        "bytes=a-b",
        "bytes=1-2-3",
        "bytes=+1-2",
    ] {
        let r = send(empty, "GET", "/f", &[("Range", range)]);
        r.refused(100);
        assert_eq!(r.header("content-length"), Some("0"), "{range}");
        assert!(r.body.is_empty(), "{range}: no body under /origin/v1/");
        let r = send(problem, "GET", "/f", &[("Range", range)]);
        r.refused(100).problem();
        assert_eq!(r.header("accept-ranges"), None);
    }
    // two Range lines are two ranges
    let two = [("Range", "bytes=0-1"), ("Range", "bytes=0-1")];
    send(problem, "GET", "/f", &two).refused(100).problem();
    for port in [empty, problem] {
        let r = send(port, "HEAD", "/f", &[("Range", "bytes=100-")]);
        assert_eq!(r.status, 416);
        assert_eq!(r.header("content-range"), Some("bytes */100"));
        assert!(r.body.is_empty());
        // a method the route does not have never reaches the arm
        let r = send(port, "POST", "/f", &[("Range", "bytes=0-1")]);
        assert_eq!(r.status, 405, "{}", r.head);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn if_range_serves_the_part_only_of_the_same_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    let data = pattern(100);
    std::fs::write(&path, &data).unwrap();
    let port = serve_plain(&path, RangeRefusal::Problem).await;
    let get =
        |range: &str, name: &str, v: &str| send(port, "GET", "/f", &[("Range", range), (name, v)]);
    let etag = send(port, "GET", "/f", &[])
        .header("etag")
        .unwrap()
        .to_string();
    let r = get("bytes=2-5", "If-Range", &etag);
    assert_eq!((r.status, r.body.as_slice()), (206, &data[2..6]));
    assert_eq!(
        r.header("etag"),
        Some(etag.as_str()),
        "one tag for all parts"
    );
    get("bytes=100-", "If-Range", &etag).refused(100).problem();
    let whole = |r: Reply, why: &str| {
        assert_eq!(r.status, 200, "{why}: {}", r.head);
        assert_eq!(r.plain().header("content-range"), None, "{why}");
        assert!(r.body == data, "{why}: the whole file");
    };
    for other in [
        "\"another\"",
        "",
        &format!("W/{etag}"),
        "Sat, 01 Jan 2028 00:00:00 GMT",
        &format!("{etag}, {etag}"),
    ] {
        whole(get("bytes=2-5", "If-Range", other), other);
        // the range is not read at all: neither a 416 nor a part
        whole(get("bytes=100-", "If-Range", other), other);
        whole(get("bytes=0-1,4-5", "If-Range", other), other);
    }
    // §7.1: the If-None-Match handling is kept, and answers before the range
    let r = get("bytes=2-5", "If-None-Match", &etag);
    assert_eq!((r.status, r.body.len()), (304, 0));
    assert_eq!(r.header("etag"), Some(etag.as_str()));
    let r = get("bytes=2-5", "If-None-Match", "\"another\"");
    assert_eq!((r.status, r.body.as_slice()), (206, &data[2..6]));
    // the file replaced by a new version: the old tag resumes nothing
    let fresh = dir.path().join("fresh");
    std::fs::write(&fresh, vec![7u8; 100]).unwrap();
    std::fs::rename(&fresh, &path).unwrap();
    let r = get("bytes=2-5", "If-Range", &etag);
    assert_eq!((r.status, r.body), (200, vec![7u8; 100]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_changes_while_it_is_served() {
    // more than the sockets hold, so the server still reads the file after the change
    const SIZE: u64 = 64 * 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    let port = serve_plain(&path, RangeRefusal::Empty).await;
    let write = |p: &Path, byte: u8| {
        let mut f = std::fs::File::create(p).unwrap();
        for _ in 0..SIZE / 1024 / 1024 {
            f.write_all(&[byte; 1024 * 1024]).unwrap();
        }
    };
    let declared = SIZE - 1;
    let start = || {
        let mut conn = open(port, "GET", "/f", &[("Range", "bytes=1-")]);
        let mut first = vec![0u8; 1024];
        let n = conn.read(&mut first).unwrap();
        first.truncate(n);
        (conn, first)
    };
    // replaced by a rename: the rest of the version its tag names, whole
    write(&path, b'a');
    let (conn, first) = start();
    write(&dir.path().join("new"), b'b');
    std::fs::rename(dir.path().join("new"), &path).unwrap();
    let r = finish(conn, first);
    assert_eq!(r.status, 206);
    assert_eq!(r.body.len() as u64, declared);
    assert!(r.body.iter().all(|b| *b == b'a'), "never a mix");
    // cut short: the connection ends short of the declared length, never padded and never
    // passed off as whole
    let (conn, first) = start();
    let f = std::fs::File::options().write(true).open(&path).unwrap();
    f.set_len(10).unwrap();
    let r = finish(conn, first);
    let named = r.plain().header("content-length").unwrap();
    assert_eq!(named, declared.to_string());
    assert!((r.body.len() as u64) < declared, "{} B", r.body.len());
    assert!(r.body.iter().all(|b| *b == b'b'));
}

// ---------------------------------------------------------------- the panel listener

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panel_listener_serves_ranges() {
    let fx = panel().await;
    let data = pattern(CHUNK + 100);
    std::fs::write(fx.bundle.join("assets/app.js"), &data).unwrap();
    let ask = |method: &str, path: &str, range: &str| {
        let h = [("Cookie", fx.cookie.as_str()), ("Range", range)];
        send(fx.port, method, path, &h)
    };
    let r = ask("GET", "/assets/app.js", "bytes=-100");
    assert_eq!(r.status, 206, "{}", r.head);
    assert_eq!(r.plain().header("accept-ranges"), Some("bytes"));
    let named = format!("bytes {CHUNK}-{}/{}", data.len() - 1, data.len());
    assert_eq!(r.header("content-range"), Some(named.as_str()));
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert!(r.body == data[CHUNK..]);
    let r = ask("HEAD", "/assets/app.js", "bytes=0-9");
    assert_eq!((r.status, r.body.len()), (206, 0));
    assert_eq!(r.header("content-length"), Some("10"));
    let r = ask("GET", "/assets/app.js", "bytes=0-1,4-5");
    r.refused(data.len() as u64).problem();
    let r = send(fx.port, "GET", "/assets/app.js", &[("Cookie", &fx.cookie)]);
    assert_eq!(r.status, 200);
    assert_eq!(r.plain().header("accept-ranges"), Some("bytes"));
    assert!(r.body == data);

    // a range opens nothing a plain request does not
    let r = send(fx.port, "GET", "/assets/app.js", &[("Range", "bytes=0-1")]);
    assert_eq!(r.status, 401, "no session: {}", r.head);
    let secret = fx.bundle.parent().unwrap().join("secret.bin");
    std::fs::write(&secret, b"outside the bundle").unwrap();
    std::os::unix::fs::symlink(&secret, fx.bundle.join("assets/link.bin")).unwrap();
    for path in ["/assets/link.bin", "/%2e%2e/secret.bin", "/../secret.bin"] {
        let r = ask("GET", path, "bytes=0-6");
        assert_eq!(r.status, 404, "{path}: {}", r.head);
    }
    let r = ask("POST", "/assets/app.js", "bytes=0-1");
    assert_ne!(r.status, 206, "GET and HEAD only");

    // the 64 MiB cap is the bundle's, not the arm's (§7.1 (5)); sparse files
    let big = fx.bundle.join("assets/big.bin");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(MAX_FILE_BYTES).unwrap();
    let r = ask("GET", "/assets/big.bin", "bytes=-4");
    assert_eq!((r.status, r.body), (206, vec![0u8; 4]));
    f.set_len(MAX_FILE_BYTES + 1).unwrap();
    let r = ask("GET", "/assets/big.bin", "bytes=-4");
    assert_eq!(r.status, 500, "{}", r.head);
    let port = serve_plain(&big, RangeRefusal::Problem).await;
    let r = send(port, "GET", "/f", &[("Range", "bytes=-4")]);
    assert_eq!((r.status, r.body), (206, vec![0u8; 4]));
}
