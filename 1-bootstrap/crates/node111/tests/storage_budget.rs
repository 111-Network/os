//! Layer 8 row D14 acceptance (`os/8-storage/README.md` §16.1 to §16.3, §4.1, §4.5, §15.1; §18 G14
//! (7) and (11); contract `getStorage`, `patchStorageSettings`, `answerStorageExportOffer`,
//! `SseStorage`): a node with the real identity handle, fabric and node-state store, driven through
//! the real dashboard app and the real housekeeping steps, every answer and frame held to the
//! contract digest.
//!
//! - `GET /storage`: the closed class set with figures that add up, `keep.effective` over `keep`
//!   under the fabric's 512 MiB minimum, `beside` outside the `agent` class's bytes, no hash, no
//!   write, the store opened for its totals;
//! - the `storage` frame on each change §16.3 lists and on nothing else, a chat turn's open and the
//!   idle pass's close included; no directory opened on the pass that sends one;
//! - the fabric's export offer: history kept until the answer, pruned to the low mark on the next
//!   pass, the answer kept over a restart;
//! - `PATCH /storage/settings`: a human on loopback only, a refused key changes nothing; a write under
//!   way holds up neither the pass nor a `GET`;
//! - 503 `store_unavailable` while the stores are not open, and for the fabric's offer without a
//!   message store.
//!
//! The budget, the store and the frame's source are process statics (one daemon per process), so
//! the tests here run one at a time (`SERIAL`).

mod common;

use axum::extract::connect_info::MockConnectInfo;
use mesh111::store::{Class as FabricClass, DiskSpace, NewMessage, Seq};
use node111::daemon::dashboard::api_v1::auth;
use node111::daemon::dashboard::{
    routes, serve_listener, ApiConfig, ApiState, DashboardState, SharedState,
};
use node111::daemon::fabric::{self, FabricConfig, FabricHandle};
use node111::daemon::housekeeping::{self, PassCtx};
use node111::daemon::state::service::{Class, StateService};
use node111::daemon::state::{self, Started};
use node111::daemon::storage::{self, budget, settings, Check, Storage};
use node111::daemon::DaemonLayout;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, OnceLock, RwLock};
use std::time::Duration;

/// One test at a time: the budget, the store and the frame's source are process statics.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const MIB: u64 = 1 << 20;
/// A consent hash in the settings file, which no answer may carry.
const HASH: &str = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";

// ---------------------------------------------------------------- contract

/// The contract digest (schemas + operations) the UI tests validate with.
struct Contract {
    schemas: Map<String, Value>,
    ops: Map<String, Value>,
}

fn digest_object(text: &str, marker: &str) -> Map<String, Value> {
    let start = text.find(marker).expect("marker") + marker.len();
    let mut it = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
    match it.next() {
        Some(Ok(Value::Object(m))) => m,
        other => panic!("contract digest {marker}: {other:?}"),
    }
}

fn contract() -> &'static Contract {
    static C: OnceLock<Contract> = OnceLock::new();
    C.get_or_init(|| {
        let path = format!(
            "{}/../../../4-interface/ui/test/contract.gen.ts",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).expect("contract.gen.ts");
        Contract {
            schemas: digest_object(&text, "export const schemas: Record<string, JsonSchema> = "),
            ops: digest_object(
                &text,
                "export const operations: Record<string, ContractOperation> = ",
            ),
        }
    })
}

/// `^…$` patterns of the contract: literals, `[…]` classes, `+`, `{n}`, `{n,m}`.
fn re_match(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat
        .strip_prefix('^')
        .and_then(|p| p.strip_suffix('$'))
        .unwrap_or_else(|| panic!("unanchored pattern {pat}"))
        .chars()
        .collect();
    enum Atom {
        Lit(char),
        Class(Vec<(char, char)>),
    }
    let mut atoms: Vec<(Atom, usize, usize)> = Vec::new();
    let mut i = 0;
    while i < p.len() {
        let atom = if p[i] == '[' {
            let mut ranges = Vec::new();
            i += 1;
            while p[i] != ']' {
                if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
                    ranges.push((p[i], p[i + 2]));
                    i += 3;
                } else {
                    ranges.push((p[i], p[i]));
                    i += 1;
                }
            }
            i += 1;
            Atom::Class(ranges)
        } else {
            i += 1;
            Atom::Lit(p[i - 1])
        };
        let (min, max) = match p.get(i) {
            Some('+') => {
                i += 1;
                (1, usize::MAX)
            }
            Some('{') => {
                let end = p[i..].iter().position(|c| *c == '}').unwrap() + i;
                let inner: String = p[i + 1..end].iter().collect();
                i = end + 1;
                match inner.split_once(',') {
                    Some((a, b)) => (a.parse().unwrap(), b.parse().unwrap()),
                    None => {
                        let n = inner.parse().unwrap();
                        (n, n)
                    }
                }
            }
            _ => (1, 1),
        };
        atoms.push((atom, min, max));
    }
    let s: Vec<char> = s.chars().collect();
    let mut at = 0;
    for (atom, min, max) in atoms {
        let mut n = 0;
        while n < max
            && at < s.len()
            && match &atom {
                Atom::Lit(c) => s[at] == *c,
                Atom::Class(r) => r.iter().any(|(a, b)| s[at] >= *a && s[at] <= *b),
            }
        {
            n += 1;
            at += 1;
        }
        if n < min {
            return false;
        }
    }
    at == s.len()
}

fn type_ok(v: &Value, t: &str) -> bool {
    match t {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => false,
    }
}

/// A port of `4-interface/ui/test/helpers/validate.ts` (the subset these shapes use).
fn validate(v: &Value, schema: &Value, path: &str, errs: &mut Vec<String>) {
    let c = contract();
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        let name = r.strip_prefix("#/components/schemas/").expect("local ref");
        let s = c
            .schemas
            .get(name)
            .unwrap_or_else(|| panic!("no schema {name}"));
        return validate(v, s, path, errs);
    }
    if let Some(alts) = schema.get("oneOf").and_then(Value::as_array) {
        let ok = alts.iter().filter(|a| {
            let mut e = Vec::new();
            validate(v, a, path, &mut e);
            e.is_empty()
        });
        if ok.count() != 1 {
            errs.push(format!("{path}: not exactly one of oneOf"));
        }
        return;
    }
    if let Some(t) = schema.get("type") {
        let types: Vec<&str> = match t {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        if !types.iter().any(|t| type_ok(v, t)) {
            errs.push(format!("{path}: expected {types:?}, got {v}"));
            return;
        }
    }
    if let Some(e) = schema.get("enum").and_then(Value::as_array) {
        if !e.contains(v) {
            errs.push(format!("{path}: {v} not in enum {e:?}"));
        }
    }
    if let Some(n) = v.as_f64() {
        if schema
            .get("minimum")
            .and_then(Value::as_f64)
            .is_some_and(|m| n < m)
        {
            errs.push(format!("{path}: below minimum"));
        }
    }
    if let Some(s) = v.as_str() {
        let len = s.encode_utf16().count() as u64;
        if schema
            .get("minLength")
            .and_then(Value::as_u64)
            .is_some_and(|m| len < m)
        {
            errs.push(format!("{path}: shorter than minLength"));
        }
        if schema
            .get("maxLength")
            .and_then(Value::as_u64)
            .is_some_and(|m| len > m)
        {
            errs.push(format!("{path}: longer than maxLength"));
        }
        if let Some(p) = schema.get("pattern").and_then(Value::as_str) {
            if !re_match(p, s) {
                errs.push(format!("{path}: {s:?} does not match {p}"));
            }
        }
    }
    if let (Some(a), Some(items)) = (v.as_array(), schema.get("items")) {
        for (i, x) in a.iter().enumerate() {
            validate(x, items, &format!("{path}[{i}]"), errs);
        }
    }
    if let Some(o) = v.as_object() {
        for k in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !o.contains_key(k) {
                errs.push(format!("{path}: missing required {k:?}"));
            }
        }
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            for (k, sub) in props {
                if let Some(x) = o.get(k) {
                    validate(x, sub, &format!("{path}.{k}"), errs);
                }
            }
        }
    }
}

fn assert_schema(name: &str, v: &Value) {
    let mut errs = Vec::new();
    validate(
        v,
        &json!({ "$ref": format!("#/components/schemas/{name}") }),
        "$",
        &mut errs,
    );
    assert!(errs.is_empty(), "{name}: {errs:#?}\n{v:#}");
}

/// The code the contract gives an error status of `op`: its text's, the digest holds the statuses.
fn code_of(op: &str, status: u16) -> &'static str {
    match (op, status) {
        (_, 400) => "bad_request",
        (_, 401) => "unauthenticated",
        ("patchStorageSettings", 403) => "loopback_only",
        ("answerStorageExportOffer", 503) => "store_unavailable",
        _ => panic!("{op}: no code for {status}"),
    }
}

/// A response against operation `op`: its success status and schema, or a valid `Problem` with
/// one of the operation's error statuses (401 is the global gate's, on every operation) and its code.
fn check_op(op: &str, r: &Resp) {
    let o = contract()
        .ops
        .get(op)
        .unwrap_or_else(|| panic!("no operation {op}"));
    let success = o["success"].as_u64().unwrap() as u16;
    if (200..300).contains(&r.status) {
        assert_eq!(r.status, success, "{op}: {}", r.body);
        if let Some(schema) = o.get("schema").filter(|s| !s.is_null()) {
            let mut errs = Vec::new();
            validate(&r.json(), schema, "$", &mut errs);
            assert!(errs.is_empty(), "{op}: {errs:#?}\n{}", r.body);
        }
    } else {
        assert_eq!(
            r.header("content-type"),
            Some("application/problem+json"),
            "{op}: {}",
            r.body
        );
        assert_schema("Problem", &r.json());
        let errors: Vec<u64> = o["errors"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_u64)
            .collect();
        assert!(
            errors.contains(&u64::from(r.status)) || r.status == 401,
            "{op}: {} is not one of {errors:?}: {}",
            r.status,
            r.body
        );
        assert_eq!(r.json()["code"], code_of(op, r.status), "{op}: {}", r.body);
    }
}

// ---------------------------------------------------------------- http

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

    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {:?}", self.body))
    }

    fn problem(&self, status: u16, code: &str) {
        assert_eq!(self.status, status, "body: {}", self.body);
        assert_eq!(self.json()["code"], code, "{}", self.body);
        assert_schema("Problem", &self.json());
    }
}

/// One request to `127.0.0.1:port` (`Connection: close`, no chunked answers here). Blocking:
/// called on a blocking thread so the server's tasks keep running.
fn http_blocking(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: Option<&Value>,
) -> Resp {
    let mut conn = TcpStream::connect(("127.0.0.1", port)).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    let payload = body.map(Value::to_string).unwrap_or_default();
    if method != "GET" {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    req.push_str("\r\n");
    req.push_str(&payload);
    conn.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    conn.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let body = raw.get(split + 4..).unwrap_or(&[]);
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Resp {
        status,
        headers,
        body: String::from_utf8_lossy(body).into_owned(),
    }
}

async fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Resp {
    let (method, path) = (method.to_string(), path.to_string());
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    tokio::task::spawn_blocking(move || {
        http_blocking(port, &method, &path, &headers, body.as_ref())
    })
    .await
    .unwrap()
}

// ---------------------------------------------------------------- the node

const LAN_PEER: &str = "192.168.1.50:40000";
const STORAGE: &str = "/api/v1/storage";
const SETTINGS: &str = "/api/v1/storage/settings";
const OFFER: &str = "/api/v1/storage/export-offer";
const CONVERSATIONS: &str = "agent/conversations";

struct Node {
    api: Arc<ApiState>,
    fabric: Arc<FabricHandle>,
    svc: StateService,
    started: Started,
    layout: DaemonLayout,
    token: auth::DaemonToken,
    /// Trusted loopback.
    port: u16,
    /// The same app, every request from a LAN peer.
    lan: u16,
}

async fn serve(api: &Arc<ApiState>, peer: Option<&str>) -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = routes::app(Arc::clone(api));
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

/// A node on `root`, its parts started in `daemon/mod.rs`'s order; the passes are the test's.
async fn node(root: &Path) -> Node {
    let layout = DaemonLayout {
        root: root.to_path_buf(),
        etc: root.join("etc"),
    };
    std::fs::create_dir_all(layout.state_dir()).unwrap();
    let ids = layout.identity_dir();
    let identity = if ids.exists() {
        node111::identity::load(&ids).unwrap()
    } else {
        node111::identity::generate(&ids).unwrap()
    };
    let dash: SharedState = Arc::new(RwLock::new(DashboardState::new("2026.11.15")));
    dash.write().unwrap().node_id = Some(identity.node_id_hex());
    let api = ApiState::new(dash, ApiConfig::new(layout.clone(), true));
    let token = auth::DaemonToken::mint().unwrap();
    api.insert_ext(token.clone());
    let started = state::start(&layout, Some(&identity));
    let mut config = FabricConfig::production(&layout, None);
    config.listen = "127.0.0.1:0".parse().unwrap();
    let fabric = fabric::start(config, Some(identity), &api).await;
    assert!(fabric.running(), "{:?}", fabric.down_reason());
    api.insert_ext(Arc::clone(&fabric));
    let b = budget::start(&layout, started.store(), None, &fabric);
    storage::start(&api, &layout.root, b, started.store(), &fabric).await;
    let port = serve(&api, None).await;
    let lan = serve(&api, Some(LAN_PEER)).await;
    Node {
        svc: StateService::of(Arc::clone(started.store())),
        api,
        fabric,
        started,
        layout,
        token,
        port,
        lan,
    }
}

impl Node {
    async fn stop(self) {
        self.fabric.shutdown().await;
        drop(self.started);
    }

    /// `GET /storage` on loopback.
    async fn status(&self) -> Value {
        let r = http(self.port, "GET", STORAGE, &[], None).await;
        check_op("getStorage", &r);
        assert_eq!(r.status, 200, "{}", r.body);
        r.json()
    }

    async fn patch(&self, body: Value) -> Resp {
        let r = http(self.port, "PATCH", SETTINGS, &[], Some(body)).await;
        check_op("patchStorageSettings", &r);
        r
    }

    async fn offer(&self, class: &str) -> Resp {
        let body = json!({ "class": class });
        let r = http(self.port, "POST", OFFER, &[], Some(body)).await;
        check_op("answerStorageExportOffer", &r);
        r
    }

    /// One housekeeping pass: the fabric's step, then the daemon's, with `disk` as the figure
    /// when given.
    async fn pass_on(&self, disk: Option<DiskSpace>) {
        let taken = self.fabric.capacity_pass(&self.api).await.unwrap();
        let disk = disk.or(taken.disk);
        housekeeping::pass(&mut PassCtx {
            disk,
            disk_low: disk.is_some_and(|d| d.below_floor()),
            fabric_live_bytes: taken.live_bytes,
            ..PassCtx::default()
        });
    }

    /// The `storage` frames `pass_on(disk)` sent, each held to the contract and to §16.3's shape.
    async fn frames(&self, disk: Option<DiskSpace>) -> Vec<Value> {
        let head = self.api.events.head();
        self.pass_on(disk).await;
        self.frames_since(head)
    }

    fn frames_since(&self, head: u64) -> Vec<Value> {
        let sent = self.api.events.subscribe(Some(head)).replay;
        let sent = sent.iter().filter(|f| f.event == "storage");
        sent.map(|f| {
            let v: Value = serde_json::from_str(&f.data).unwrap();
            assert_schema("SseStorage", &v);
            assert_eq!(ids(&v), ["fabric", "agent", "heal", "logs"], "{v:#}");
            assert!(v.get("settings").is_none(), "{v:#}");
            for c in v["classes"].as_array().unwrap() {
                assert!(c.get("beside").is_none() && c.get("at_least").is_none());
            }
            v
        })
        .collect()
    }

    fn file(&self, path: &str) -> PathBuf {
        self.layout.root.join(path)
    }

    /// `n` conversations of 64 KiB each.
    fn converse(&self, n: usize) {
        for i in 0..n {
            let id = format!("c-{i}");
            self.svc
                .put(CONVERSATIONS, &id, "chat", &[b'x'; 64 << 10])
                .unwrap();
        }
    }
}

fn ids(status: &Value) -> Vec<&str> {
    let classes = status["classes"].as_array().unwrap();
    classes.iter().map(|c| c["id"].as_str().unwrap()).collect()
}

fn class<'a>(status: &'a Value, id: &str) -> &'a Value {
    let classes = status["classes"].as_array().unwrap();
    classes.iter().find(|c| c["id"] == id).unwrap()
}

fn seed(root: &Path, files: &[(&str, usize)]) {
    for (path, len) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![b'x'; *len]).unwrap();
    }
}

/// Every file under `root`: its size, its mtime and its bytes.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u64, i64, i64, Vec<u8>)> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            let m = std::fs::symlink_metadata(&path).unwrap();
            if m.is_dir() {
                dirs.push(path);
            } else if m.is_file() {
                let bytes = std::fs::read(&path).unwrap();
                out.insert(path, (m.len(), m.mtime(), m.mtime_nsec(), bytes));
            }
        }
    }
    out
}

/// The opens and reads of a set of directories, from the kernel (inotify).
struct Opens(std::os::fd::OwnedFd);

impl Opens {
    fn of(dirs: &[PathBuf]) -> Opens {
        use std::os::fd::{AsRawFd, FromRawFd};
        // SAFETY: no pointer is passed; the result is checked before it is owned.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        // SAFETY: `fd` is a descriptor just made, owned here only.
        let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        for d in dirs {
            let path = std::ffi::CString::new(d.as_os_str().as_bytes()).unwrap();
            // SAFETY: `path` is a NUL-terminated string that outlives the call.
            let wd = unsafe {
                libc::inotify_add_watch(
                    fd.as_raw_fd(),
                    path.as_ptr(),
                    libc::IN_OPEN | libc::IN_ACCESS,
                )
            };
            assert!(
                wd >= 0,
                "{}: {}",
                d.display(),
                std::io::Error::last_os_error()
            );
        }
        Opens(fd)
    }

    /// Whether any happened since the last call.
    fn seen(&self) -> bool {
        let mut buf = [0u8; 65536];
        let mut any = false;
        let mut f = std::fs::File::from(self.0.try_clone().unwrap());
        while f.read(&mut buf).is_ok_and(|n| n > 0) {
            any = true;
        }
        any
    }
}

// ---------------------------------------------------------------- GET /storage

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_status_adds_up_and_a_get_writes_nothing() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    seed(
        root,
        &[
            ("releases/2026.11.1/bin/111", 1000),
            ("bridge/deltachat/accounts.db", 200),
            ("agent/work/task-1/out.txt", 70),
            ("agent/legacy-v0/chat.json", 7),
            ("agent/proposals/broken.json", 5),
        ],
    );
    // a disk so small that the fabric's 512 MiB minimum is over its share, and every hash the file
    // may hold
    let file = json!({
        "schema": 1,
        "keep_default": 400 * MIB,
        "consents": { "datasets_serve": HASH },
        "update_without_copy": [{ "release": "2026.12.1", "store": "fabric", "hash": HASH }],
    });
    std::fs::create_dir_all(root.join("state")).unwrap();
    std::fs::write(settings::path(&root.join("state")), file.to_string()).unwrap();

    let n = node(root).await;
    n.converse(3);
    let held = n.svc.usage_of(Class::Agent).unwrap().bytes;
    assert!(held > 3 * (64 << 10));
    n.stop().await;

    // a new start: nothing is open and the totals are not known until the read below
    let n = node(root).await;
    n.pass_on(None).await;
    n.pass_on(None).await;
    assert!(!n.svc.store().is_open() && n.svc.store().totals().is_none());
    let before = snapshot(root);
    let v = n.status().await;
    assert!(
        n.svc.store().is_open(),
        "§2.2 rule 7: opened for its totals"
    );
    assert_eq!(v["node_state"]["state"], "open");
    n.status().await;
    let mut after = snapshot(root);
    // SQLite's own, made by an open: the index of a WAL that holds nothing
    after.retain(|p, (len, ..)| {
        let shm = p.ends_with("node/state.db-shm");
        !shm && !(p.ends_with("node/state.db-wal") && *len == 0)
    });
    assert!(before == after, "a GET wrote a file");

    assert_eq!(v["schema"], 1);
    assert_eq!(
        ids(&v),
        [
            "fabric",
            "agent",
            "heal",
            "logs",
            "datasets",
            "updates",
            "components",
            "bridge",
            "kb"
        ]
    );
    let bytes = |id: &str| class(&v, id)["bytes"].as_u64().unwrap();
    assert_eq!(bytes("agent"), held);
    assert!(bytes("fabric") > 0, "the pass's figure");
    assert_eq!((bytes("updates"), bytes("bridge")), (1000, 200));
    assert_eq!((bytes("datasets"), bytes("kb")), (0, 0));

    // the caps add up to `keep.effective`, which is over `keep`
    let budgeted = v["classes"].as_array().unwrap().iter();
    let caps: u64 = budgeted.filter_map(|c| c["cap"].as_u64()).sum();
    let keep = &v["keep"];
    assert_eq!(keep["effective"], caps);
    assert_eq!(class(&v, "fabric")["cap"], 512 * MIB);
    assert_eq!(
        (&keep["bytes"], &keep["default"]),
        (&json!(400 * MIB), &json!(400 * MIB))
    );
    assert!(caps > 400 * MIB);
    for c in v["classes"].as_array().unwrap() {
        assert_eq!(c["cap"].is_u64(), c["budgeted"] == true, "{c}");
    }

    // beside the agent class, on it alone, and never in its bytes
    let beside = &class(&v, "agent")["beside"];
    let walk = |bytes: u64| json!({ "bytes": bytes, "at_least": false });
    assert_eq!(
        *beside,
        json!({ "spool": walk(5), "work": walk(70), "legacy_v0": walk(7) })
    );
    assert!(class(&v, "heal").get("beside").is_none());
    assert_eq!(
        v["node_state"]["file_bytes"],
        std::fs::metadata(n.file("node/state.db")).unwrap().len()
    );
    assert_eq!(
        v["notices"],
        json!([{ "kind": "unreadable_agent_files", "count": 1 }])
    );

    // the bearer reads all of it; no hash is in it; a LAN peer without a session gets nothing
    let bearer = format!("Bearer {}", n.token.as_str());
    let r = http(n.port, "GET", STORAGE, &[("Authorization", &bearer)], None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.json()["settings"]["origin"]["datasets"] == false);
    assert!(!r.body.contains(HASH) && !r.body.contains(n.token.as_str()));
    http(n.lan, "GET", STORAGE, &[], None)
        .await
        .problem(401, "unauthenticated");
    n.stop().await;
}

/// `disk.origin` (§5.1): `state/origin/` on another filesystem, here through a link into
/// `/dev/shm`; null on the root's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_filesystem_under_origin_shows_its_own_figures() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let n = node(dir.path()).await;
    let v = n.status().await;
    let disk = &v["disk"];
    assert_eq!(disk["origin"], Value::Null);
    let root = fabric::disk_space(dir.path()).unwrap();
    assert_eq!(
        (&disk["total"], &disk["floor"], &disk["disk_low"]),
        (
            &json!(root.total),
            &json!(root.floor()),
            &json!(root.below_floor())
        )
    );

    let shm = tempfile::tempdir_in("/dev/shm");
    let other = shm.as_ref().ok().filter(|s| {
        let dev = |p: &Path| std::fs::metadata(p).unwrap().dev();
        dev(s.path()) != dev(dir.path())
    });
    match other {
        Some(other) => {
            std::os::unix::fs::symlink(other.path(), n.file("state/origin")).unwrap();
            let total = fabric::disk_space(other.path()).unwrap().total;
            let origin = n.status().await["disk"]["origin"].clone();
            assert_eq!(origin["total"], total);
            assert_ne!(json!(root.total), total);
        }
        None => eprintln!("no second filesystem here: disk.origin not checked"),
    }
    n.stop().await;
}

// ---------------------------------------------------------------- the frame

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_frame_is_sent_on_the_listed_changes_and_on_nothing_else() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let n = node(dir.path()).await;
    let quiet = |frames: Vec<Value>, what: &str| assert!(frames.is_empty(), "{what}: {frames:#?}");
    quiet(n.frames(None).await, "the first pass");
    quiet(n.frames(None).await, "an unchanged pass");

    // a chat turn opens the store, an idle pass closes it
    n.converse(60);
    assert!(n.svc.store().is_open());
    quiet(n.frames(None).await, "a turn's open");
    quiet(n.frames(None).await, "the idle close");
    assert!(!n.svc.store().is_open());

    // `disk_low`, and back
    let total = 1000 * MIB;
    let low = Some(DiskSpace { free: 1, total });
    let f = n.frames(low).await;
    assert_eq!(f.len(), 1, "{f:#?}");
    let floor = total / 100;
    assert_eq!(
        f[0]["disk"],
        json!({ "free": 1, "total": total, "floor": floor, "disk_low": true, "origin": null })
    );
    let none_due = json!({ "fabric": null, "node_state": null });
    assert_eq!(f[0]["integrity"], none_due);
    quiet(n.frames(low).await, "still low");
    let f = n.frames(None).await;
    assert_eq!(f.len(), 1);
    assert_eq!(f[0]["disk"]["disk_low"], false);

    // a class's `full`: a budget the agent alone is over
    let head = n.api.events.head();
    let r = n.patch(json!({ "keep_bytes": 3 * MIB })).await;
    assert_eq!(r.status, 200, "{}", r.body);
    quiet(n.frames_since(head), "a setting");
    let f = n.frames(None).await;
    assert_eq!(f.len(), 1);
    let agent = class(&f[0], "agent");
    assert_eq!(
        (&agent["full"], &agent["export_offer_needed"]),
        (&json!(true), &json!(true))
    );
    let held = agent["bytes"].as_u64().unwrap();
    assert!(held > 60 * (64 << 10), "nothing went before the answer");
    quiet(n.frames(None).await, "still full");

    // the answer sends nothing; the reclaim it lets the next pass make does
    let head = n.api.events.head();
    assert_eq!(n.offer("agent").await.status, 204);
    assert_eq!(
        class(&n.status().await, "agent")["export_offer_needed"],
        false
    );
    quiet(n.frames_since(head), "an answer and a read");
    let f = n.frames(None).await;
    assert_eq!(f.len(), 1);
    let agent = class(&f[0], "agent");
    assert_eq!(agent["full"], false);
    assert!(agent["bytes"].as_u64() <= agent["cap"].as_u64(), "{agent}");

    // a reclaim that changes nothing else on the list
    n.converse(60);
    n.pass_on(None).await;
    n.converse(60);
    let f = n.frames(None).await;
    assert_eq!(f.len(), 1, "a reclaim: {f:#?}");

    // `unavailable`, with its reason, and back
    n.pass_on(None).await;
    n.pass_on(None).await;
    n.pass_on(None).await;
    assert!(!n.svc.store().is_open());
    let (db, aside) = (n.file("node/state.db"), n.file("node/aside"));
    std::fs::rename(&db, &aside).unwrap();
    std::os::unix::fs::symlink("gone/state.db", &db).unwrap();
    assert!(n.svc.put(CONVERSATIONS, "c-x", "chat", b"{}").is_err());
    let f = n.frames(None).await;
    assert_eq!(f.len(), 1);
    assert_eq!(f[0]["node_state"]["state"], "unavailable");
    assert!(f[0]["node_state"]["reason"].is_string());
    let r = n.offer("heal").await;
    r.problem(503, "store_unavailable");
    quiet(n.frames(None).await, "still unavailable");
    std::fs::rename(&aside, &db).unwrap();
    n.svc.put(CONVERSATIONS, "c-x", "chat", b"{}").unwrap();
    let f = n.frames(None).await;
    assert_eq!(f.len(), 1);
    assert_eq!(f[0]["node_state"]["reason"], Value::Null);

    // `integrity`, at once and not on the next pass
    for (check, reads) in [(Check::Checking, "checking"), (Check::Ok, "ok")] {
        let head = n.api.events.head();
        storage::publish_now(settings::StorageStore::NodeState, check);
        storage::publish_now(settings::StorageStore::NodeState, check);
        let f = n.frames_since(head);
        assert_eq!(f.len(), 1);
        assert_eq!(
            f[0]["integrity"],
            json!({ "fabric": null, "node_state": reads })
        );
    }
    quiet(n.frames(None).await, "the pass after a check");
    n.stop().await;

    // a check may end before the first pass: the frame's figures are whole all the same
    let n = node(dir.path()).await;
    let head = n.api.events.head();
    storage::publish_now(settings::StorageStore::Fabric, Check::Checking);
    let f = n.frames_since(head);
    assert_eq!(f.len(), 1);
    let total = fabric::disk_space(dir.path()).unwrap().total;
    assert_eq!(f[0]["disk"]["total"], total);
    let held = n.svc.usage_of(Class::Agent).unwrap().bytes;
    assert!(held > 0);
    assert_eq!(class(&f[0], "agent")["bytes"], held);
    quiet(n.frames(None).await, "the first pass");
    n.stop().await;
}

/// §4.3 step 2, §16.3: the kernel sees no directory of a walked class opened by a pass, also not by
/// one that sends a frame; the `GET` opens them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_that_sends_a_frame_walks_no_tree() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let trees = [
        "releases/1",
        "bridge/deltachat",
        "cache/packages",
        "agent/work/t",
        "agent/legacy-v0",
        "state/origin/blob",
    ];
    for t in trees {
        seed(dir.path(), &[(&format!("{t}/file"), 9)]);
    }
    let n = node(dir.path()).await;
    let opens = Opens::of(&trees.map(|t| n.file(t)));
    let f = n
        .frames(Some(DiskSpace {
            free: 1,
            total: 1000 * MIB,
        }))
        .await;
    assert_eq!(f.len(), 1);
    assert!(!opens.seen(), "the pass opened a tree");
    let v = n.status().await;
    assert_eq!(class(&v, "updates")["bytes"], 9);
    assert!(opens.seen(), "the GET walks them");
    n.stop().await;
}

// ---------------------------------------------------------------- the fabric's export offer

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fabric_prunes_history_only_after_its_offer_is_answered() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let n = node(dir.path()).await;
    assert_eq!(n.patch(json!({ "keep_bytes": 3 * MIB })).await.status, 200);
    const MESSAGES: u64 = 60;
    let messages = |n: &Node| {
        let fabric = Arc::clone(&n.fabric);
        async move {
            let f = fabric.fabric().unwrap();
            f.with_store(|s| s.message_count().unwrap()).await.unwrap()
        }
    };
    let fill = n.fabric.fabric().unwrap().with_store(|s| {
        for i in 1..=MESSAGES {
            let msg = NewMessage {
                peer: [3; 32],
                sender: [3; 32],
                stream: 0,
                kind: 1,
                class: FabricClass::Human,
                body: &[b'x'; 64 << 10],
                blob_refs: None,
                reason: None,
                pinned: false,
            };
            s.receive_message(&msg, Seq { epoch: 1, n: i }).unwrap();
        }
    });
    fill.await.unwrap();

    // the first pass sets the watermark, the second prunes under it
    n.pass_on(None).await;
    let f = n.frames(None).await;
    assert_eq!(f.len(), 1, "store_full: {f:#?}");
    let v = n.status().await;
    for v in [&f[0], &v] {
        let c = class(v, "fabric");
        assert_eq!(
            (&c["export_offer_needed"], &c["full"]),
            (&json!(true), &json!(false))
        );
        assert!(c["bytes"].as_u64() > c["cap"].as_u64(), "{c}");
    }
    assert!(n.frames(None).await.is_empty());
    assert_eq!(messages(&n).await, MESSAGES, "no history went unasked");

    assert_eq!(n.offer("fabric").await.status, 204);
    let c = class(&n.status().await, "fabric").clone();
    assert_eq!(c["export_offer_needed"], false);
    assert_eq!(messages(&n).await, MESSAGES, "the answer removes nothing");

    let f = n.frames(None).await;
    assert_eq!(f.len(), 1, "store_full cleared");
    let c = class(&f[0], "fabric");
    let (bytes, high) = (c["bytes"].as_u64().unwrap(), c["cap"].as_u64().unwrap());
    assert!(bytes > 0 && bytes <= high - high / 8, "the low mark: {c}");
    assert!(messages(&n).await < MESSAGES);
    n.stop().await;

    // one offer per class: the answer is the store's, and holds after a restart
    let n = node(dir.path()).await;
    let f = n.fabric.fabric().unwrap();
    f.with_store(|s| {
        let tiny = mesh111::store::Watermarks { high: 0, low: 0 };
        s.set_watermarks(tiny).unwrap();
        s.prune(DiskSpace::UNKNOWN).unwrap();
        assert!(s.store_full() || s.message_count().unwrap() == 0);
    })
    .await
    .unwrap();
    n.fabric.refresh_facts().await;
    assert_eq!(
        class(&n.status().await, "fabric")["export_offer_needed"],
        false
    );
    n.stop().await;
}

// ---------------------------------------------------------------- the settings

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_budget_is_written_by_a_human_on_loopback_only() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let n = node(dir.path()).await;
    let path = settings::path(&n.layout.state_dir());
    let stored = || std::fs::read(&path).unwrap();
    let first = stored();
    let body = || Some(json!({ "keep_bytes": 5 * MIB }));

    // the agent's bearer, on loopback too; a LAN peer without a session; a paired session
    let bearer = format!("Bearer {}", n.token.as_str());
    let auth = [("Authorization", bearer.as_str())];
    for port in [n.port, n.lan] {
        let r = http(port, "PATCH", SETTINGS, &auth, body()).await;
        r.problem(401, "unauthenticated");
        let r = http(
            port,
            "POST",
            OFFER,
            &auth,
            Some(json!({ "class": "agent" })),
        )
        .await;
        r.problem(401, "unauthenticated");
    }
    let r = http(n.lan, "PATCH", SETTINGS, &[], body()).await;
    r.problem(401, "unauthenticated");
    let code = auth::read_pair_code(&n.layout.state_dir())
        .unwrap()
        .unwrap();
    let r = http(
        n.lan,
        "POST",
        "/api/v1/auth/pair",
        &[],
        Some(json!({ "code": code })),
    )
    .await;
    let cookie = r.header("set-cookie").expect("a session").to_string();
    let cookie = [("Cookie", cookie.split(';').next().unwrap())];
    let r = http(n.lan, "PATCH", SETTINGS, &cookie, body()).await;
    check_op("patchStorageSettings", &r);
    r.problem(403, "loopback_only");
    assert_eq!(stored(), first, "nothing was written");
    // the session reads every setting, and answers an offer
    let r = http(n.lan, "GET", STORAGE, &cookie, None).await;
    let was = r.json()["settings"].clone();
    assert_eq!(was["keep_bytes"], Value::Null);
    assert_eq!(was["keep_default"], r.json()["keep"]["default"]);
    let r = http(
        n.lan,
        "POST",
        OFFER,
        &cookie,
        Some(json!({ "class": "heal" })),
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.body);

    // a partial merge: each key leaves the others
    let publisher = "ab".repeat(32);
    let url = "https://origin.example.org/v1";
    let r = n
        .patch(json!({
            "keep_bytes": 900 * MIB,
            "caps": { "agent": 7 * MIB },
            "logs": { "max_file_bytes": MIB },
            "follow": [publisher],
            "sources": { publisher.as_str(): [url] },
        }))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = n.patch(json!({ "caps": { "heal": 2 * MIB } })).await;
    let mut want = json!({
        "keep_bytes": 900 * MIB,
        "keep_default": was["keep_default"],
        "caps": { "agent": 7 * MIB, "heal": 2 * MIB },
        "logs": { "max_file_bytes": MIB },
        "follow": [publisher],
        "sources": { publisher.as_str(): [url] },
        "origin": was["origin"],
    });
    assert_eq!(r.json(), want);
    let v = n.status().await;
    assert_eq!(v["settings"], want);
    assert_eq!(
        (&v["keep"]["bytes"], &v["keep"]["rule"]),
        (&json!(900 * MIB), &json!("user"))
    );
    assert_eq!(class(&v, "agent")["cap"], 7 * MIB);
    assert_eq!(class(&v, "heal")["cap"], 2 * MIB);

    // a refused key refuses the whole change
    let kept = stored();
    for bad in [
        json!([]),
        json!({ "keep_bytes": -1 }),
        json!({ "keep_bytes": "5" }),
        json!({ "keep_bytes": u64::MAX }),
        json!({ "keep_default": 5 }),
        json!({ "update_without_copy": [] }),
        json!({ "consents": {} }),
        json!({ "caps": { "fabric": 5 } }),
        json!({ "caps": null }),
        json!({ "logs": { "max_file_bytes": 0 } }),
        json!({ "logs": { "max_files": 3 } }),
        json!({ "follow": ["AB"] }),
        json!({ "sources": { publisher.as_str(): ["ftp://x.example.org"] } }),
        json!({ "sources": { "nobody": [url] } }),
        json!({ "origin": { "datasets": true } }),
        json!({ "origin": { "max_streams": 4 } }),
        json!({ "origin": null, "accept_warning": HASH }),
        json!({ "accept_warning": "yes" }),
        json!({ "keep_bytes": 5, "caps": { "agent": 5 }, "logs": { "max_file_bytes": 0 } }),
    ] {
        let r = n.patch(bad.clone()).await;
        assert_eq!(
            (r.status, &r.json()["code"]),
            (400, &json!("bad_request")),
            "{bad}"
        );
    }
    for bad in [
        json!({}),
        json!({ "class": "logs" }),
        json!({ "class": null }),
        json!({ "class": "agent", "store": "fabric" }),
    ] {
        let r = http(n.port, "POST", OFFER, &[], Some(bad)).await;
        check_op("answerStorageExportOffer", &r);
        r.problem(400, "bad_request");
    }
    assert_eq!(stored(), kept, "a refused change wrote");
    assert_eq!(n.status().await["settings"], want);

    // null goes back to the default and the shares
    let r = n
        .patch(json!({ "keep_bytes": null, "caps": { "agent": null, "heal": null } }))
        .await;
    want["keep_bytes"] = Value::Null;
    want["caps"] = json!({ "agent": null, "heal": null });
    assert_eq!(r.json(), want);
    let held = settings::load(&n.layout.state_dir()).unwrap().settings;
    assert_eq!((held.keep_bytes(), held.log_max_file_bytes()), (None, MIB));
    n.stop().await;
}

/// An invalid `state/storage.json` that cannot be moved aside until one of the names it returns is
/// free.
fn stuck_settings(root: &Path) -> (PathBuf, impl Fn(u32) -> PathBuf) {
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let file = settings::path(&state);
    std::fs::write(&file, "{oops").unwrap();
    let name = file.display().to_string();
    let taken = move |i: u32| PathBuf::from(format!("{name}.invalid-{i}"));
    for i in 1..=1000 {
        std::fs::write(taken(i), "").unwrap();
    }
    (file, taken)
}

/// §4.2, §15.1: while the settings file can neither be read nor moved aside the budget has no
/// figure; the status says so, and only a pass, never a `GET`, moves the file once it can.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_settings_file_reads_as_unknown_and_is_left_to_the_pass() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (file, taken) = stuck_settings(dir.path());
    let n = node(dir.path()).await;
    n.pass_on(None).await;
    let v = n.status().await;
    assert!(v.get("settings").is_none(), "{v:#}");
    assert_eq!(
        (&v["keep"]["bytes"], &v["keep"]["effective"]),
        (&json!(0), &json!(0))
    );
    assert!(v["classes"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["cap"].is_null()));
    let r = http(
        n.port,
        "PATCH",
        SETTINGS,
        &[],
        Some(json!({ "keep_bytes": MIB })),
    )
    .await;
    r.problem(500, "internal");
    assert_eq!(n.patch(json!({})).await.status, 200, "a change of nothing");

    std::fs::remove_file(taken(1)).unwrap();
    assert!(n.status().await.get("settings").is_none());
    assert_eq!(std::fs::read(&file).unwrap(), b"{oops", "a GET moved it");
    n.pass_on(None).await;
    assert_eq!(std::fs::read(taken(1)).unwrap(), b"{oops");
    let v = n.status().await;
    assert_eq!(v["settings"]["keep_bytes"], Value::Null);
    assert_eq!(v["settings"]["keep_default"], v["keep"]["default"]);
    assert!(v["keep"]["bytes"].as_u64() > Some(0));
    n.stop().await;
}

/// While a write of the settings file is under way, a pass still ends, its frame is sent and a `GET`
/// answers what is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_settings_write_holds_up_neither_the_pass_nor_a_get() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let n = node(dir.path()).await;
    let storage = n.api.ext::<Arc<Storage>>().unwrap();
    let (writing, is_writing) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let write = std::thread::spawn(move || {
        // the change runs under the file's lock, as the write after it does
        let written = storage.update(|s| {
            writing.send(()).unwrap();
            let _ = released.recv_timeout(Duration::from_secs(60));
            s.set_keep_bytes(Some(9 * MIB))
        });
        written.unwrap().0.keep_bytes()
    });
    is_writing.recv().unwrap();
    let within = Duration::from_secs(20);
    let low = DiskSpace {
        free: 1,
        total: 1000 * MIB,
    };
    let head = n.api.events.head();
    let pass = tokio::task::spawn_blocking(move || {
        let ctx = PassCtx {
            disk: Some(low),
            disk_low: true,
            ..PassCtx::default()
        };
        housekeeping::pass(&mut { ctx });
    });
    let passed = tokio::time::timeout(within, pass).await;
    let read = tokio::time::timeout(within, n.status()).await;
    release.send(()).unwrap();
    assert_eq!(write.join().unwrap(), Some(9 * MIB));
    passed.expect("the pass waited for the write").unwrap();
    assert_eq!(n.frames_since(head).len(), 1);
    let read = read.expect("the GET waited for the write");
    assert_eq!(read["settings"]["keep_bytes"], Value::Null);
    assert_eq!(n.status().await["settings"]["keep_bytes"], 9 * MIB);
    n.stop().await;
}

/// The settings the budget reads late, once it can, are the `GET`'s at once: the pass's end, on a
/// runtime worker, goes to no file for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_passs_end_waits_for_no_settings_file() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (_, taken) = stuck_settings(dir.path());
    let n = node(dir.path()).await;
    assert!(n.status().await.get("settings").is_none());
    std::fs::remove_file(taken(1)).unwrap();
    let ctx = PassCtx::default();
    budget::on_pass(&ctx);

    let elsewhere = tempfile::tempdir().unwrap();
    let (held, is_held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let other_hand = std::thread::spawn(move || {
        // one lock is over every read and write of a settings file
        let held = settings::update(elsewhere.path(), |_| {
            held.send(()).unwrap();
            let _ = released.recv_timeout(Duration::from_secs(60));
            Ok::<_, settings::SettingsError>(())
        });
        assert!(held.is_ok());
    });
    is_held.recv().unwrap();
    let within = Duration::from_secs(20);
    let end = tokio::task::spawn_blocking(move || storage::on_pass_end(&ctx));
    let ended = tokio::time::timeout(within, end).await;
    let read = tokio::time::timeout(within, n.status()).await;
    release.send(()).unwrap();
    other_hand.join().unwrap();
    ended.expect("the pass's end waited for the file").unwrap();
    let v = read.expect("the GET waited for the file");
    assert_eq!(v["settings"]["keep_default"], v["keep"]["default"]);
    n.stop().await;
}

// ---------------------------------------------------------------- the stores not open

/// The dashboard answers before the stores are opened: a 503 that says so, no figures of 0 and no
/// setting changed. A message store that is not open refuses its own offer only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_that_is_not_open_is_said_in_the_contracts_code() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let layout = DaemonLayout {
        root: dir.path().to_path_buf(),
        etc: dir.path().join("etc"),
    };
    std::fs::create_dir_all(layout.state_dir()).unwrap();
    let dash: SharedState = Arc::new(RwLock::new(DashboardState::new("2026.11.15")));
    let api = ApiState::new(dash, ApiConfig::new(layout.clone(), true));
    let port = serve(&api, None).await;
    http(port, "GET", STORAGE, &[], None)
        .await
        .problem(503, "store_unavailable");
    http(port, "PATCH", SETTINGS, &[], Some(json!({})))
        .await
        .problem(503, "store_unavailable");
    for class in ["fabric", "agent", "heal"] {
        let body = json!({ "class": class });
        let r = http(port, "POST", OFFER, &[], Some(body)).await;
        check_op("answerStorageExportOffer", &r);
        r.problem(503, "store_unavailable");
    }
    assert!(!settings::path(&layout.state_dir()).exists());

    let no_message_store = |r: Resp| {
        check_op("answerStorageExportOffer", &r);
        r.problem(503, "store_unavailable");
        let title = r.json()["title"].clone();
        assert!(title.as_str().unwrap().contains("message store"), "{title}");
    };
    // started without an identity: neither store has a key, and the status says so
    let started = state::start(&layout, None);
    let fabric = fabric::start(FabricConfig::production(&layout, None), None, &api).await;
    assert!(!fabric.running());
    api.insert_ext(Arc::clone(&fabric));
    let b = budget::start(&layout, started.store(), None, &fabric);
    storage::start(&api, &layout.root, b, started.store(), &fabric).await;
    let body = json!({ "class": "fabric" });
    no_message_store(http(port, "POST", OFFER, &[], Some(body)).await);
    let r = http(port, "GET", STORAGE, &[], None).await;
    check_op("getStorage", &r);
    assert_eq!(r.json()["node_state"]["state"], "unavailable", "{}", r.body);
    drop(started);

    // opened, and stopped since
    let n = node(dir.path()).await;
    n.fabric.shutdown().await;
    no_message_store(n.offer("fabric").await);
    assert_eq!(n.offer("agent").await.status, 204);
    n.stop().await;
}
