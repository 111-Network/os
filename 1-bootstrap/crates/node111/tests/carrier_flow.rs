//! Layer 7 row D11 acceptance (`os/7-relay/README.md` §3.1, §3.2, §5.9, §6.1, §6.2, §12): the
//! carrier on the forwarder, against the stdlib stub `7-relay/verify/stub-ntfy.py`.
//!
//! Real hubs (the identity handle, the fabric, the relay settings, the carrier runtime) on
//! loopback; members enrolled at each; two hubs paired through the carrier; a message from a
//! member of hub A to a member of hub B crosses the stub. The stub's request log (its stderr)
//! is read per topic: `topic(A→B)` and `topic(B→A)` tell the two hubs' requests apart.
//!
//! - nothing is built while a switch is off (no subscription, task, thread, request); turning it
//!   on builds with no request before an event; turning it off tears down;
//! - one drain, post, drain on a `Forward` event; the row commits on the far ack only; an ack is
//!   posted once; the carrier bound set on build and cleared on teardown (the forward gate);
//! - the re-post rule: never on an ordinary flush, once on "Flush now", once on a `since` miss
//!   (with the `since=all` re-read);
//! - a 413 returns the row (refused, none left); a 429 keeps it;
//! - the metered stop and the licensed refusal (no request; the routes' 409s);
//! - a frame from anyone but the pair is dropped and counted, the cursor moves past it;
//! - 5B: one held stream on `111d-ntfy-5b`, one post per `Forward` event, the far ack arriving
//!   on the stream; the thread gone after the teardown.
//!
//! Every test spawns its own stub (killed on drop) and runs alone ([`SERIAL`]): the 5B test
//! counts threads by name and the `gateway` row is a process static.

use axum::extract::connect_info::MockConnectInfo;
use id111::keyset::NodeId;
use mesh111::fabric::{PairRole, PairVia};
use mesh111::store::{Dir, MsgState};
use node111::daemon::carrier::{ntfy, CarrierRuntime, RuntimeOptions, TAKE_MAX};
use node111::daemon::dashboard::api_v1::auth::DaemonToken;
use node111::daemon::dashboard::api_v1::relay7;
use node111::daemon::dashboard::{routes, ApiConfig, ApiState, DashboardState, SharedState};
use node111::daemon::fabric::{self, FabricConfig, FabricHandle};
use node111::daemon::housekeeping::{self, Housekeeping};
use node111::daemon::relay::netwatch::{self, NetRead, NetWatch, Opener};
use node111::daemon::relay::pair::{self, pair_within, PairAttempts, PairPick};
use node111::daemon::relay::settings::{
    self as rs, CarrierKind, CarrierMode, ConsentKind, MeteredLink, MeteredMatch, RelaySettings,
};
use node111::daemon::relay::{self, consent, gateway, metered, CarrierHook};
use node111::daemon::transport::netlink::LinkEvents;
use node111::daemon::DaemonLayout;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// One test at a time (threads counted by name; the `gateway` row is a process static).
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ---------------------------------------------------------------- the stub

fn stub_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../7-relay/verify/stub-ntfy.py")
}

/// One request as the stub logged it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Req {
    method: String,
    path: String,
    status: u16,
}

impl Req {
    fn topic(&self) -> &str {
        self.path
            .trim_start_matches('/')
            .split(['/', '?'])
            .next()
            .unwrap_or("")
    }
    fn is_poll(&self, topic: &str) -> bool {
        self.method == "GET" && self.topic() == topic && self.path.contains("poll=1")
    }
    fn is_post(&self, topic: &str) -> bool {
        self.method == "POST" && self.topic() == topic
    }
}

/// A running `stub-ntfy.py`; its stderr request log read into [`Stub::log`]; killed on drop.
struct Stub {
    child: Option<Child>,
    port: u16,
    args: Vec<String>,
    log: Arc<Mutex<Vec<Req>>>,
}

impl Stub {
    fn start(args: &[&str]) -> Stub {
        let mut s = Stub {
            child: None,
            port: 0,
            args: args.iter().map(|a| a.to_string()).collect(),
            log: Arc::new(Mutex::new(Vec::new())),
        };
        s.spawn(0);
        s
    }

    fn spawn(&mut self, port: u16) {
        let mut child = Command::new("python3")
            .arg("-I")
            .arg(stub_path())
            .args(["--port", &port.to_string()])
            .args(&self.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("python3 runs the stub");
        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("stdout piped"))
            .read_line(&mut line)
            .expect("the stub prints its port");
        let bound: u16 = line.trim().parse().expect("a port number");
        assert!(
            port == 0 || bound == port,
            "a restart rebinds the same port"
        );
        let err = child.stderr.take().expect("stderr piped");
        let log = self.log.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                // stub-ntfy: 127.0.0.1 "GET /t/json?poll=1&since=all HTTP/1.1" 200 -
                let Some((_, rest)) = line.split_once('"') else {
                    continue;
                };
                let Some((req, tail)) = rest.split_once('"') else {
                    continue;
                };
                let mut r = req.split_whitespace();
                let (Some(m), Some(p)) = (r.next(), r.next()) else {
                    continue;
                };
                let status = tail
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                log.lock().unwrap().push(Req {
                    method: m.into(),
                    path: p.into(),
                    status,
                });
            }
        });
        self.port = bound;
        self.child = Some(child);
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn requests(&self) -> Vec<Req> {
        self.log.lock().unwrap().clone()
    }

    fn kill(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// The process dies and its cache with it; the new one binds the same port.
    fn restart(&mut self) {
        self.kill();
        self.spawn(self.port);
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.kill();
    }
}

// ---------------------------------------------------------------- in front of the stub

/// The answer of a sign-in page.
const SIGN_IN: &str = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1/\r\n\
                       Content-Length: 0\r\nConnection: close\r\n\r\n";
/// A limiter's answer.
const UNAVAILABLE: &str = "HTTP/1.1 503 Service Unavailable\r\n\
    Content-Length: 0\r\nConnection: close\r\n\r\n";
const UNAUTHORIZED: &str = "HTTP/1.1 401 Unauthorized\r\n\
    Content-Length: 0\r\nConnection: close\r\n\r\n";
const LIMITED: &str = "HTTP/1.1 429 Too Many Requests\r\n\
                       Content-Length: 0\r\nConnection: close\r\n\r\n";
/// A limiter's answer that names its wait.
const LIMITED_4_S: &str = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 4\r\n\
                           Content-Length: 0\r\nConnection: close\r\n\r\n";

/// What stands between one hub and the stub: it passes requests on, or answers them itself.
#[derive(Clone)]
struct Front {
    port: u16,
    /// What the first line of a request answered here has in it (`""`: every one) and the answer;
    /// `None`: passed on.
    own: Arc<Mutex<Option<(&'static str, &'static str)>>>,
    /// The requests answered here: the first line and when.
    answered: Arc<Mutex<Vec<(String, Instant)>>>,
    /// How long an answer from here takes.
    late: Arc<Mutex<Duration>>,
    /// The connections passed on.
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Front {
    fn of(stub: &Stub) -> Front {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let front = Front {
            port: l.local_addr().unwrap().port(),
            own: Arc::default(),
            answered: Arc::default(),
            late: Arc::default(),
            open: Arc::default(),
        };
        let (f, to) = (front.clone(), stub.port);
        std::thread::spawn(move || {
            for c in l.incoming().map_while(Result::ok) {
                let f = f.clone();
                std::thread::spawn(move || f.serve(c, to));
            }
        });
        front
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Answer what has `line` in its first line with `answer` from now on; what is open is cut.
    fn answers(&self, line: &'static str, answer: &'static str) {
        *self.own.lock().unwrap() = Some((line, answer));
        for c in self.open.lock().unwrap().drain(..) {
            let _ = c.shutdown(Shutdown::Both);
        }
    }

    fn passes(&self) {
        *self.own.lock().unwrap() = None;
    }

    /// When a request whose first line has `what` in it was answered here.
    fn answered(&self, what: &str) -> Vec<Instant> {
        let a = self.answered.lock().unwrap();
        a.iter()
            .filter(|(l, _)| l.contains(what))
            .map(|a| a.1)
            .collect()
    }

    /// The held stream's tries that were answered here.
    fn dials(&self) -> usize {
        self.answered("/json?since=").len()
    }

    fn serve(&self, mut c: TcpStream, to: u16) {
        let mut head = [0u8; 4096];
        let n = c.read(&mut head).unwrap_or(0);
        let head = &head[..n];
        let line = String::from_utf8_lossy(head.split(|b| *b == b'\r').next().unwrap());
        let own = *self.own.lock().unwrap();
        if let Some((_, answer)) = own.filter(|(l, _)| line.contains(l)) {
            let mut answered = self.answered.lock().unwrap();
            answered.push((line.into_owned(), Instant::now()));
            drop(answered);
            let late = *self.late.lock().unwrap();
            std::thread::sleep(late);
            let _ = c.write_all(answer.as_bytes());
            let _ = c.shutdown(Shutdown::Write);
            // the rest of a body is read, so the close is no reset
            let _ = c.set_read_timeout(Some(Duration::from_secs(1)));
            let _ = std::io::copy(&mut c, &mut std::io::sink());
            return;
        }
        let mut up = TcpStream::connect(("127.0.0.1", to)).unwrap();
        up.write_all(head).unwrap();
        let (mut c2, mut up2) = (c.try_clone().unwrap(), up.try_clone().unwrap());
        self.open
            .lock()
            .unwrap()
            .extend([c.try_clone().unwrap(), up.try_clone().unwrap()]);
        std::thread::spawn(move || std::io::copy(&mut c2, &mut up2));
        let _ = std::io::copy(&mut up, &mut c);
        let _ = c.shutdown(Shutdown::Both);
        let _ = up.shutdown(Shutdown::Both);
    }
}

// ---------------------------------------------------------------- a scripted netlink watch

/// A netlink source the test fires: each send is one forced change.
struct Fired(tokio::sync::mpsc::UnboundedReceiver<()>);

impl LinkEvents for Fired {
    fn next_change(
        &mut self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<()>> + Send + '_>> {
        Box::pin(self.0.recv())
    }
    fn take_forced(&mut self) -> bool {
        true
    }
}

struct FiredOpener(Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<()>>>);

impl Opener for FiredOpener {
    fn open(&self, _groups: u32) -> anyhow::Result<Box<dyn LinkEvents>> {
        match self.0.lock().unwrap().take() {
            Some(rx) => Ok(Box::new(Fired(rx))),
            None => anyhow::bail!("opened once"),
        }
    }
}

struct StillNet;

impl NetRead for StillNet {
    fn routes(&self) -> Option<u64> {
        Some(1)
    }
    fn addresses(&self) -> Option<u64> {
        Some(1)
    }
}

/// A netlink watch whose changes the test fires (`tx.send(())`).
fn fired_watch() -> (&'static NetWatch, tokio::sync::mpsc::UnboundedSender<()>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let cfg = netwatch::Config {
        quiet: Duration::from_millis(30),
        max_wait: Duration::from_millis(200),
        poll_unit: Duration::from_secs(60),
        termux: false,
    };
    let w = NetWatch::new(
        cfg,
        Box::new(FiredOpener(Mutex::new(Some(rx)))),
        Arc::new(StillNet),
    );
    (Box::leak(Box::new(w)), tx)
}

/// A Termux host that hides everything (§3.4): no netlink bind, no readable table.
struct Blind;

impl Opener for Blind {
    fn open(&self, _groups: u32) -> anyhow::Result<Box<dyn LinkEvents>> {
        anyhow::bail!("no netlink here")
    }
}

impl NetRead for Blind {
    fn routes(&self) -> Option<u64> {
        None
    }
    fn addresses(&self) -> Option<u64> {
        None
    }
}

/// The watch of a [`Blind`] host: one poll every `gateway.termux_poll_min` × `unit`.
fn blind_watch(unit: Duration) -> &'static NetWatch {
    let cfg = netwatch::Config {
        quiet: Duration::from_millis(30),
        max_wait: Duration::from_millis(200),
        poll_unit: unit,
        termux: true,
    };
    Box::leak(Box::new(NetWatch::new(
        cfg,
        Box::new(Blind),
        Arc::new(Blind),
    )))
}

// ---------------------------------------------------------------- nodes

struct Node {
    api: Arc<ApiState>,
    fabric: Arc<FabricHandle>,
    /// The daemon's housekeeping interval for `fabric` (Layer 8 row D1), alive as long as it.
    _house: Housekeeping,
    rt: Option<Arc<CarrierRuntime>>,
    port: u16,
    layout: DaemonLayout,
    id: NodeId,
    _dir: tempfile::TempDir,
}

fn test_config(layout: &DaemonLayout, hub: bool) -> FabricConfig {
    let mut c = FabricConfig::production(layout, None);
    c.listen = "127.0.0.1:0".parse().unwrap();
    c.tcp.refuse_loopback = false;
    c.tcp.backoff_min = Duration::from_millis(30);
    c.tcp.backoff_max = Duration::from_millis(200);
    c.tcp.handshake_timeout = Duration::from_secs(3);
    c.hub_default = hub;
    c.enroll_timeout = Duration::from_secs(1);
    c.housekeeping = Duration::from_millis(200);
    c
}

/// The settings of a hub whose carrier is on: the gateway, ntfy at `server`, `mode`, `metered`,
/// and the `carrier_enable` consent owed for them.
fn carrier_on(server: &str, mode: CarrierMode, metered: Vec<MeteredLink>) -> RelaySettings {
    let mut s = RelaySettings::default();
    s.set_gateway_enabled(true);
    s.set_carrier_kind(CarrierKind::Ntfy);
    s.set_ntfy_server(Some(server)).unwrap();
    s.set_carrier_mode(mode, false).unwrap();
    s.set_metered(metered).unwrap();
    let c = consent::carrier_enable_for(&s).unwrap();
    s.set_consent_hash(ConsentKind::CarrierEnable, Some(&c.hash))
        .unwrap();
    s
}

fn options(watch: Option<&'static NetWatch>, licensed: Arc<AtomicBool>) -> RuntimeOptions {
    RuntimeOptions {
        netwatch: watch,
        termux: false,
        keepalive: Duration::from_secs(1),
        connect_timeout: Duration::from_secs(3),
        request_timeout: Duration::from_secs(10),
        net_wait: (Duration::ZERO, Duration::ZERO),
        licensed: Arc::new(move || licensed.load(Ordering::SeqCst)),
        metered_active: Arc::new(|_m: &MeteredMatch| true),
        // the daemon's: no wake inside a test that does not ask for shorter ones
        retry_held: (Duration::from_secs(5), Duration::from_secs(60)),
        retry_5a: (Duration::from_secs(60), Duration::from_secs(900)),
    }
}

/// A node: `hub` (the hub role), `settings` seeded in `state/relay.json`, and, for a hub, the
/// carrier runtime with `opts` registered before `relay::start` (as the daemon runs it).
async fn node(hub: bool, settings: Option<RelaySettings>, opts: Option<RuntimeOptions>) -> Node {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("state")).unwrap();
    let layout = DaemonLayout {
        root: dir.path().to_path_buf(),
        etc: dir.path().join("etc"),
    };
    if let Some(s) = &settings {
        rs::save(&layout.state_dir(), s).unwrap();
    }
    let identity = node111::identity::generate(&layout.identity_dir()).unwrap();
    let hex = identity.node_id_hex();
    let id = NodeId::from(id111::encoding::hex_decode(&hex).unwrap());
    let dash: SharedState = Arc::new(RwLock::new(DashboardState::new("2026.11.15")));
    dash.write().unwrap().node_id = Some(hex);
    let api = ApiState::new(dash, ApiConfig::new(layout.clone(), false));
    let fabric = fabric::start(test_config(&layout, hub), Some(identity), &api).await;
    assert!(fabric.running(), "{:?}", fabric.down_reason());
    api.insert_ext(Arc::clone(&fabric));
    // the daemon's one housekeeping interval, spawned where `daemon/mod.rs` spawns it: it
    // refreshes the facts and the pair views every `housekeeping` (200 ms here)
    let house = housekeeping::spawn(&api, &fabric);
    let rt = opts.map(|o| {
        let rt = CarrierRuntime::new(&api, &fabric, o);
        api.insert_ext(rt.clone() as Arc<dyn CarrierHook>);
        rt
    });
    relay::start(&api, &fabric);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = routes::app(Arc::clone(&api)).layer(MockConnectInfo(
        "127.0.0.1:40000".parse::<SocketAddr>().unwrap(),
    ));
    tokio::spawn(async move { axum::serve(listener, app).await });
    Node {
        api,
        fabric,
        _house: house,
        rt,
        port,
        layout,
        id,
        _dir: dir,
    }
}

impl Node {
    fn rt(&self) -> &Arc<CarrierRuntime> {
        self.rt.as_ref().expect("a hub with a runtime")
    }

    fn settings(&self) -> RelaySettings {
        relay7::cell(&self.api).settings()
    }

    /// Write `s` as `PATCH /relay/settings` would and run what follows a write (the hook).
    fn write(&self, s: &RelaySettings) {
        rs::save(&self.layout.state_dir(), s).unwrap();
        relay7::cell(&self.api).replace(s.clone());
        relay::carrier_hook(&self.api).reconfigure(s);
    }

    /// `POST /relay/carrier/{what}` on the loopback dashboard: (status, body).
    fn carrier(&self, what: &str) -> (u16, Value) {
        self.http("POST", &format!("relay/carrier/{what}"), "{}")
    }

    /// `PATCH /fabric/settings` with this hub role: the settings answered.
    fn hub_role(&self, on: bool) -> Value {
        let (status, v) = self.http(
            "PATCH",
            "fabric/settings",
            &format!(r#"{{"hub_role":{on}}}"#),
        );
        assert_eq!((status, v["hub_role"].as_bool()), (200, Some(on)), "{v}");
        v
    }

    /// One request to `/api/v1/{path}` on the loopback dashboard: (status, body).
    fn http(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        self.http_as(method, path, body, "")
    }

    /// [`Node::http`] with `header` lines (each ended by CRLF) added.
    fn http_as(&self, method: &str, path: &str, body: &str, header: &str) -> (u16, Value) {
        let mut conn = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let req = format!(
            "{method} /api/v1/{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{header}\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        conn.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        conn.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw).into_owned();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    async fn forward_rows(&self) -> u64 {
        self.fabric
            .fabric()
            .unwrap()
            .with_store(|s| s.forward_stats())
            .await
            .unwrap()
            .unwrap()
            .0
    }

    async fn counters(&self) -> mesh111::fabric::Counters {
        self.fabric
            .fabric()
            .unwrap()
            .status()
            .await
            .unwrap()
            .counters
    }

    async fn reposts(&self, far: &NodeId) -> u32 {
        let st = self.fabric.fabric().unwrap().status().await.unwrap();
        st.paired
            .iter()
            .find(|v| v.hub.node_id == *far)
            .map_or(0, |v| v.reposts)
    }

    async fn idle(&self) {
        until(30, "the carrier is idle", || async {
            self.rt().idle().then_some(())
        })
        .await;
    }
}

async fn until<T, F: std::future::Future<Output = Option<T>>>(
    secs: u64,
    what: &str,
    mut f: impl FnMut() -> F,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

/// Enrol a member at `hub` (before any pairing pins a key there).
async fn member_of(hub: &Node) -> Node {
    let m = node(false, None, None).await;
    let at = hub.fabric.listen_addr().await.unwrap();
    let offer = hub.fabric.fabric().unwrap().offer(Some(at)).await.unwrap();
    m.fabric
        .fabric()
        .unwrap()
        .enroll(at, &offer.code, Some(&offer.card))
        .await
        .unwrap();
    m.fabric.sync_settings().await.unwrap();
    m
}

/// `a` and `b` paired through the carrier, both records whole.
async fn pair_carrier(a: &Node, b: &Node) {
    let bundle = |n: &Node| {
        let n = (Arc::clone(&n.fabric), n.layout.root.clone());
        async move {
            pair::offer(&n.0, &n.1, PairRole::Peer, PairVia::Carrier)
                .await
                .unwrap()["bundle"]["text"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };
    let pick = |bundle: String| PairPick {
        bundle,
        role: PairRole::Peer,
        via: PairVia::Carrier,
        lan: false,
        accept_warning: None,
    };
    let at = Arc::new(PairAttempts::default());
    let bt = Arc::new(PairAttempts::default());
    let addressless = |t: String| {
        pair::PairBundle {
            address: None,
            ..pair::PairBundle::parse(&t).unwrap()
        }
        .text()
    };
    let r = pair_within(
        &a.fabric,
        &at,
        &a.layout.root,
        pick(addressless(bundle(b).await)),
        Duration::from_secs(60),
    )
    .await;
    assert!(r.is_ok(), "{r:?}");
    let r = pair_within(
        &b.fabric,
        &bt,
        &b.layout.root,
        pick(bundle(a).await),
        Duration::from_secs(60),
    )
    .await;
    assert!(r.is_ok(), "{r:?}");
    let whole = |n: &Node, far: NodeId| {
        n.fabric
            .persisted()
            .fabric
            .paired_hubs
            .iter()
            .any(|p| p.node_id == far && p.whole())
    };
    until(30, "both carrier pairs whole", || async {
        (whole(a, b.id) && whole(b, a.id)).then_some(())
    })
    .await;
}

/// `from` knows `to`'s current card (its home-hub hint).
async fn knows(from: &Node, to: &Node) {
    let card = to.fabric.fabric().unwrap().card().await.unwrap().text;
    from.fabric
        .fabric()
        .unwrap()
        .add_contact_card(&card)
        .await
        .unwrap();
}

/// The two topics: `topic(A→B)` (A posts, B drains) and `topic(B→A)`.
fn topics(a: &Node, b: &Node) -> (String, String) {
    let (sa, sb) = (a.fabric.sealer().unwrap(), b.fabric.sealer().unwrap());
    let x = sa.carrier_topic_x25519(&sb.enc_pubkey()).unwrap();
    let k = ntfy::topic_key(&x, &sa.enc_pubkey(), &sb.enc_pubkey()).unwrap();
    (ntfy::topic(&k, &a.id, &b.id), ntfy::topic(&k, &b.id, &a.id))
}

/// Two hubs paired through the carrier at `stub` (A in `mode_a`), a member at each, each member
/// knowing the other.
struct World {
    a: Node,
    b: Node,
    ma: Node,
    mb: Node,
    t_ab: String,
    t_ba: String,
    net_a: tokio::sync::mpsc::UnboundedSender<()>,
}

async fn world(stub: &Stub, mode_a: CarrierMode) -> World {
    world_with(stub, mode_a, vec![], |_| {}).await
}

/// [`world`] with A's metered rules and a last edit of A's seeded settings.
async fn world_with(
    stub: &Stub,
    mode_a: CarrierMode,
    metered_a: Vec<MeteredLink>,
    edit_a: impl FnOnce(&mut RelaySettings),
) -> World {
    let mut sa = carrier_on(&stub.url(), mode_a, metered_a);
    edit_a(&mut sa);
    world_of(stub, sa, |_| {}).await
}

/// Two hubs as [`world`], A with the settings `sa` and its options edited (B's at the stub).
async fn world_of(
    stub: &Stub,
    sa: RelaySettings,
    edit_opts: impl FnOnce(&mut RuntimeOptions),
) -> World {
    let (wa, net_a) = fired_watch();
    let off = Arc::new(AtomicBool::new(false));
    let mut oa = options(Some(wa), off.clone());
    edit_opts(&mut oa);
    let a = node(true, Some(sa), Some(oa)).await;
    let b = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off)),
    )
    .await;
    let ma = member_of(&a).await;
    let mb = member_of(&b).await;
    pair_carrier(&a, &b).await;
    knows(&ma, &mb).await;
    knows(&mb, &ma).await;
    let (t_ab, t_ba) = topics(&a, &b);
    World {
        a,
        b,
        ma,
        mb,
        t_ab,
        t_ba,
        net_a,
    }
}

async fn send(from: &Node, to: &Node, text: &str) {
    from.fabric
        .fabric()
        .unwrap()
        .send(to.id, text, None)
        .await
        .unwrap();
}

fn count(reqs: &[Req], f: impl Fn(&Req) -> bool) -> usize {
    reqs.iter().filter(|r| f(r)).count()
}

/// Threads of this process named `name`.
fn threads_named(name: &str) -> usize {
    std::fs::read_dir("/proc/self/task")
        .map(|d| {
            d.filter_map(Result::ok)
                .filter(|e| {
                    std::fs::read_to_string(e.path().join("comm"))
                        .is_ok_and(|c| c.trim_end() == name)
                })
                .count()
        })
        .unwrap_or(0)
}

/// Established TCP connections to `port` on loopback (`/proc/net/tcp`, state 01).
fn held_connections(port: u16) -> usize {
    let hex = format!(":{port:04X}");
    std::fs::read_to_string("/proc/net/tcp")
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.len() > 3 && f[2].ends_with(&hex) && f[3] == "01"
        })
        .count()
}

fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

fn state_file(n: &Node) -> String {
    std::fs::read_to_string(rs::path(&n.layout.state_dir())).unwrap_or_default()
}

// ---------------------------------------------------------------- tests

/// The harness runs the daemon's composition (Layer 8 row D1 moved the housekeeping interval out
/// of `fabric::start` into `housekeeping::spawn`, which `daemon/mod.rs` calls after the fabric):
/// a node built by [`node`] refreshes the `fabric` facts and the per-pair views the carrier and
/// the `gateway` row read on its own, every `housekeeping` period (200 ms here), with no event,
/// frame or route asking (each `refresh_facts` stamps `FabricHandle::pair_views().at`). Without
/// the interval nothing refreshes them after `fabric::start`'s one read, and this suite's flows
/// run on whatever else happens to wake the fabric.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_refreshes_its_facts_and_pair_views_on_its_own() {
    let _one = SERIAL.lock().await;
    let n = node(true, None, None).await;
    let mut at = n.fabric.pair_views().at.expect("read at start");
    // three refreshes take about 0.6 s; the 10 s leave a starved runner room (each tick waits on
    // the fabric's store), and a node with no interval gets none however long it waits
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut refreshes = 0;
    while refreshes < 3 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{refreshes} refreshes of the pair views in 10 s at a 200 ms period: the node runs \
             no housekeeping interval"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        let now = n.fabric.pair_views().at.expect("read at start");
        if now > at {
            refreshes += 1;
            at = now;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_built_while_off_and_no_request_before_an_event() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let (watch, net) = fired_watch();
    let off = Arc::new(AtomicBool::new(false));
    let on = carrier_on(&stub.url(), CarrierMode::FiveA, vec![]);
    // every switch off but one: the gateway off; no consent; not a hub
    let mut gw_off = on.clone();
    gw_off.set_gateway_enabled(false);
    let mut no_consent = on.clone();
    no_consent
        .set_consent_hash(ConsentKind::CarrierEnable, None)
        .unwrap();
    let mut no_carrier = on.clone();
    no_carrier.set_carrier_kind(CarrierKind::None);
    let h = node(
        true,
        Some(gw_off.clone()),
        Some(options(Some(watch), off.clone())),
    )
    .await;
    for s in [&gw_off, &no_consent, &no_carrier, &RelaySettings::default()] {
        h.write(s);
        let st = h.rt().stats();
        assert!(!st.built && st.builds == 0, "{st:?}");
        assert_eq!(watch.subscribers(), 0, "no netlink subscription");
        assert!(!h.rt().check() && !h.rt().flush(), "nothing starts");
    }
    let member = node(false, Some(on.clone()), Some(options(None, off.clone()))).await;
    member.write(&on);
    assert!(
        !member.rt().stats().built,
        "never on a node without the hub role"
    );
    assert_eq!(threads_named(ntfy::THREAD_5B), 0);
    // on: built, subscribed, and still no request before an event
    h.write(&on);
    assert!(h.rt().stats().built);
    assert_eq!(watch.subscribers(), 1);
    // a no-op write keeps it as it is (idempotent, cheap)
    h.write(&on);
    h.write(&h.settings());
    assert_eq!(h.rt().stats().builds, 1);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(stub.requests().is_empty(), "{:?}", stub.requests());
    assert_eq!(h.rt().carrier_stats().unwrap().wire_bytes, 0);
    // an address change is a check: with no pair, the server's health route, once
    net.send(()).unwrap();
    until(10, "the check", || async {
        (stub.requests().len() == 1).then_some(())
    })
    .await;
    h.idle().await;
    let r = stub.requests();
    assert_eq!(
        (r[0].method.as_str(), r[0].path.as_str()),
        ("GET", "/v1/health")
    );
    // Check now through the route: started; Flush now too
    let (s, v) = h.carrier("check");
    assert_eq!((s, v["started"].as_bool()), (202, Some(true)), "{v}");
    h.idle().await;
    // off: torn down, unsubscribed; Check now starts nothing
    h.write(&gw_off);
    let st = h.rt().stats();
    assert!(!st.built && st.teardowns == 1, "{st:?}");
    until(5, "the subscription dropped", || async {
        (watch.subscribers() == 0).then_some(())
    })
    .await;
    let n = stub.requests().len();
    let _ = net.send(());
    let (s, v) = h.carrier("check");
    assert_eq!((s, v["started"].as_bool()), (202, Some(false)), "{v}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(stub.requests().len(), n);
}

/// security.md S5: a neighbour's router advertisements, one after the other. The first change is a
/// check at once, the ones after it share a few, and the last one still gets its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_of_the_network_one_after_the_other_share_their_checks() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let (watch, net) = fired_watch();
    let mut opts = options(Some(watch), Arc::new(AtomicBool::new(false)));
    opts.net_wait = (Duration::from_millis(400), Duration::from_secs(60));
    let on = carrier_on(&stub.url(), CarrierMode::FiveA, vec![]);
    let h = node(true, Some(on), Some(opts)).await;
    let began = Instant::now();
    net.send(()).unwrap();
    until(3, "the first check", || async {
        (stub.requests().len() == 1).then_some(())
    })
    .await;
    // every change here is a burst of its own for the watch (30 ms of quiet end one)
    let mut sent = 1;
    while began.elapsed() < Duration::from_millis(2_000) {
        net.send(()).unwrap();
        sent += 1;
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    // at 0, 0.8 and 2.4 s
    let n = stub.requests().len();
    assert!(
        sent > 20 && (1..=3).contains(&n),
        "{sent} changes, {n} checks"
    );
    until(5, "the last change's check", || async {
        (stub.requests().len() == 3).then_some(())
    })
    .await;
    // what a person asks for waits for nothing
    let (s, v) = h.carrier("check");
    assert_eq!((s, v["started"].as_bool()), (202, Some(true)), "{v}");
    until(3, "Check now", || async {
        (stub.requests().len() == 4).then_some(())
    })
    .await;
}

/// The bytes of the saved metered window, all links and slots.
fn saved(h: &Node) -> u64 {
    let w = h.settings().metered_window().clone();
    let slots = w.links.iter().flat_map(|l| &l.slots);
    slots.map(|s| s.bytes).sum()
}

/// The next change may start a round only in a while, and the default route moves to a metered link
/// whose cap was spent before: the held stream stops at once all the same. What passed over the link
/// without a cap is not charged to the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_stream_stops_when_the_route_moves_to_a_spent_link() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "0.2"]);
    let moved = Arc::new(AtomicBool::new(false));
    let on = moved.clone();
    let cap = ssid_cap(10_000);
    let spent = |s: &mut RelaySettings| {
        let mut w = s.metered_window().clone();
        let clock = metered::Clock::now().unwrap();
        assert!(metered::count(
            s.metered(),
            &mut w,
            &clock,
            &|_| true,
            10_000
        ));
        s.set_metered_window(w).unwrap();
    };
    let mut sa = carrier_on(&stub.url(), CarrierMode::FiveB, cap);
    spent(&mut sa);
    let w = world_of(&stub, sa, move |o| {
        o.net_wait = (Duration::from_secs(600), Duration::from_secs(900));
        o.metered_active = Arc::new(move |_| on.load(Ordering::SeqCst));
    })
    .await;
    until(10, "A holds the stream", || async {
        (w.a.rt().held() == Some(w.b.id)).then_some(())
    })
    .await;
    w.net_a.send(()).unwrap(); // the change that uses the wait up
    until(20, "2,000 bytes over the free link", || async {
        (w.a.rt().carrier_stats().unwrap().wire_bytes > 2_000).then_some(())
    })
    .await;
    assert_eq!(w.a.rt().held(), Some(w.b.id));
    moved.store(true, Ordering::SeqCst);
    w.net_a.send(()).unwrap();
    until(3, "the stream stopped", || async {
        (w.a.rt().held().is_none() && threads_named(ntfy::THREAD_5B) == 0).then_some(())
    })
    .await;
    w.a.idle().await;
    let over = saved(&w.a) - 10_000;
    assert!(over < 1_000, "{over} bytes of the free link are charged");
}

/// Bytes pass over a metered link and cannot be saved (`state/` is a link to itself: no read, no write), and the
/// route leaves the link: they are charged to it once they can be.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bytes_that_could_not_be_saved_are_charged_to_their_link_later() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let metered = Arc::new(AtomicBool::new(true));
    let mut opts = options(None, Arc::new(AtomicBool::new(false)));
    let on = metered.clone();
    opts.metered_active = Arc::new(move |_| on.load(Ordering::SeqCst));
    let carrier = carrier_on(&stub.url(), CarrierMode::FiveA, ssid_cap(100_000_000));
    let h = node(true, Some(carrier), Some(opts)).await;
    let wire = || h.rt().carrier_stats().unwrap().wire_bytes;
    let round = || async {
        assert!(h.rt().check());
        h.idle().await;
    };
    let (state, aside) = (h.layout.state_dir(), h.layout.root.join("aside"));
    std::fs::rename(&state, &aside).unwrap();
    std::os::unix::fs::symlink(&state, &state).unwrap();
    round().await;
    let over_it = wire();
    assert!(over_it > 0);
    metered.store(false, Ordering::SeqCst);
    round().await;
    std::fs::remove_file(&state).unwrap();
    std::fs::rename(&aside, &state).unwrap();
    assert_eq!(saved(&h), 0);
    let until_here = wire();
    round().await;
    assert!(
        (over_it..=until_here).contains(&saved(&h)),
        "{over_it} {}",
        saved(&h)
    );
    round().await;
    assert!(
        saved(&h) <= until_here,
        "what passes over the free link now is free"
    );
}

/// A round that hangs without a byte sent, and the change that brings the route back comes while it
/// does: the next round starts when that one ends, not when the long wait before it would be over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_that_comes_back_during_a_failing_round_is_asked_when_it_ends() {
    let _one = SERIAL.lock().await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (gone, asked) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
    );
    let backlog = {
        let l = listener.try_clone().unwrap();
        // SAFETY: `l` owns a valid open descriptor for the whole call.
        move |n| assert_eq!(unsafe { libc::listen(l.as_raw_fd(), n) }, 0)
    };
    let (off, seen) = (gone.clone(), asked.clone());
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(5));
        let Ok((mut c, _)) = (match off.load(Ordering::SeqCst) {
            true => continue,
            false => listener.accept(),
        }) else {
            continue;
        };
        c.set_nonblocking(false).unwrap();
        c.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        if c.read(&mut [0u8; 4096]).unwrap_or(0) > 0 {
            seen.fetch_add(1, Ordering::SeqCst);
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{}");
        }
    });
    let (watch, net) = fired_watch();
    let mut opts = options(Some(watch), Arc::new(AtomicBool::new(false)));
    opts.net_wait = (Duration::from_millis(100), Duration::from_secs(60));
    opts.connect_timeout = Duration::from_millis(800);
    let on = carrier_on(&format!("http://{addr}"), CarrierMode::FiveA, vec![]);
    let h = node(true, Some(on), Some(opts)).await;
    let n = || asked.load(Ordering::SeqCst);
    // changes until the wait is 3.2 s, and the last of them has had its round
    while n() < 4 {
        net.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    net.send(()).unwrap();
    until(10, "the round of the last change", || async {
        (n() == 5).then_some(())
    })
    .await;
    h.idle().await;
    tokio::time::sleep(Duration::from_millis(3_400)).await;
    assert_eq!(n(), 5);

    // the route goes: a connection is not refused, it hangs
    gone.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;
    backlog(0);
    let quick = Duration::from_millis(50);
    let full: Vec<_> = (0..3)
        .map(|_| TcpStream::connect_timeout(&addr, quick))
        .collect();
    let began = Instant::now();
    net.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!h.rt().idle(), "the round hangs");
    // and comes back
    drop(full);
    backlog(128);
    gone.store(false, Ordering::SeqCst);
    net.send(()).unwrap();
    until(10, "the round of the route that came back", || async {
        (n() == 6).then_some(())
    })
    .await;
    assert!(
        began.elapsed() < Duration::from_millis(2_400),
        "{:?}",
        began.elapsed()
    );
}

/// Integrated review (V10), carrier 6: §5.11 and §16 hold when the hub role changes, not only at
/// the next relay settings write. Off: the carrier is torn down and an address change asks the
/// server nothing. On: it is built, a start with the role off included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hub_role_change_builds_and_tears_down_the_carrier() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let (watch, net) = fired_watch();
    let off = Arc::new(AtomicBool::new(false));
    let on = carrier_on(&stub.url(), CarrierMode::FiveA, vec![]);
    let h = node(
        true,
        Some(on.clone()),
        Some(options(Some(watch), off.clone())),
    )
    .await;
    assert!(h.rt().stats().built);
    // a fabric settings write that leaves the role as it is changes nothing here
    h.hub_role(true);
    assert_eq!((h.rt().stats().builds, h.rt().stats().teardowns), (1, 0));
    h.hub_role(false);
    let st = h.rt().stats();
    assert!(!st.built && st.teardowns == 1, "{st:?}");
    until(5, "the subscription dropped", || async {
        (watch.subscribers() == 0).then_some(())
    })
    .await;
    let _ = net.send(());
    let (s, v) = h.carrier("check");
    assert_eq!((s, v["started"].as_bool()), (202, Some(false)), "{v}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(stub.requests().is_empty(), "{:?}", stub.requests());
    // the other direction, on a node that started without the role
    let n = node(false, Some(on), Some(options(None, off))).await;
    assert!(!n.rt().stats().built);
    n.hub_role(true);
    assert!(n.rt().stats().built, "{:?}", n.rt().stats());
    let (s, v) = n.carrier("check");
    assert_eq!((s, v["started"].as_bool()), (202, Some(true)), "{v}");
    n.idle().await;
}

/// The same when the client leaves before the answer: the role change waits here behind a relay
/// settings write, and the carrier follows it all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hub_role_change_whose_client_leaves_still_reaches_the_carrier() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let off = Arc::new(AtomicBool::new(false));
    let on = carrier_on(&stub.url(), CarrierMode::FiveA, vec![]);
    let h = node(true, Some(on), Some(options(None, off))).await;
    assert!(h.rt().stats().built);
    let write = relay7::cell(&h.api).write_lock().await;
    let body = r#"{"hub_role":false}"#;
    let mut conn = TcpStream::connect(("127.0.0.1", h.port)).unwrap();
    let req = format!(
        "PATCH /api/v1/fabric/settings HTTP/1.1\r\nHost: 127.0.0.1\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    conn.write_all(req.as_bytes()).unwrap();
    until(10, "the role is off", || async {
        (!h.fabric.persisted().fabric.hub_role).then_some(())
    })
    .await;
    drop(conn);
    // the server sees the client go and drops the request
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(h.rt().stats().built, "the follow-up waits for the write");
    drop(write);
    until(5, "the carrier is torn down", || async {
        (!h.rt().stats().built).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drain_post_drain_commits_on_the_far_ack_and_posts_an_ack_once() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let w = world(&stub, CarrierMode::FiveA).await;
    assert!(stub.requests().is_empty(), "nothing before an event");
    let rss_before = rss_kb();
    send(&w.ma, &w.mb, "across the carrier").await;
    // A's Forward event: drain (B→A), post (A→B), drain once, stop
    until(30, "A posted", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    let rss_during = rss_kb();
    w.a.idle().await;
    let a_reqs: Vec<Req> = stub
        .requests()
        .into_iter()
        .filter(|r| r.topic() == w.t_ab || r.topic() == w.t_ba)
        .collect();
    assert_eq!(a_reqs.len(), 3, "{a_reqs:?}");
    assert!(a_reqs[0].is_poll(&w.t_ba) && a_reqs[0].path.contains("since=all"));
    assert!(a_reqs[1].is_post(&w.t_ab) && a_reqs[1].status == 200);
    assert!(a_reqs[2].is_poll(&w.t_ba));
    assert_eq!(held_connections(stub.port), 0, "5A holds no connection");
    // posted is not committed: the row waits for the far hub's ack
    assert_eq!(w.a.forward_rows().await, 1);
    // B's Flush now: B drains the put, answers the ack, drains once
    let (s, v) = w.b.carrier("flush");
    assert_eq!((s, v["started"].as_bool()), (202, Some(true)), "{v}");
    // the ack is B's first post; MB's delivery report to MA (MB → B → the carrier → A) rides
    // with it or follows it in a round of B's own, at times within one poll of this wait
    until(30, "B posted the ack", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ba)) >= 1).then_some(())
    })
    .await;
    w.b.idle().await;
    assert_eq!(w.a.forward_rows().await, 1, "still: A has not read the ack");
    // B's drain cursor is saved after the fabric took the batch (C13)
    assert!(
        w.b.settings().drain_cursor(&w.t_ab).is_some(),
        "{}",
        state_file(&w.b)
    );
    // A's check reads the ack: the row commits
    let (s, _) = w.a.carrier("check");
    assert_eq!(s, 202);
    until(30, "A committed on the ack", || async {
        (w.a.forward_rows().await == 0).then_some(())
    })
    .await;
    w.a.idle().await;
    // the member at B gets it
    until(30, "MB holds the message", || async {
        let th = w.mb.fabric.fabric()?.thread(w.ma.id, 10).await.ok()?;
        (!th.messages.is_empty()).then_some(())
    })
    .await;
    // its delivery report crosses back when B's rounds take it: A checks until MA holds the
    // delivery, so B has posted the report and A has posted its ack, and nothing more is owed
    // between the hubs (that ack, once B reads it, commits B's row and asks for no answer)
    until(30, "MA's message delivered", || async {
        w.a.rt().check();
        w.a.idle().await;
        let th = w.ma.fabric.fabric()?.thread(w.mb.id, 10).await.ok()?;
        th.messages
            .iter()
            .any(|m| m.dir == Dir::Own && m.state == MsgState::Delivered)
            .then_some(())
    })
    .await;
    w.b.idle().await;
    // the ack is posted once: B's next check posts nothing to A, by B's own count and by the
    // stub's log (read once it holds every post B made: a thread of its own reads the stderr)
    let b_posts = || w.b.rt().carrier_stats().unwrap().posts;
    let posted = b_posts();
    let logged = until(10, "the stub logged B's posts", || async {
        let n = count(&stub.requests(), |r| r.is_post(&w.t_ba));
        (n as u64 >= posted).then_some(n)
    })
    .await;
    w.b.rt().check();
    w.b.idle().await;
    assert_eq!(b_posts(), posted, "B posted again");
    assert_eq!(count(&stub.requests(), |r| r.is_post(&w.t_ba)), logged);
    eprintln!(
        "D11 record: RSS of the test process {rss_before} kB before, {rss_during} kB during a \
         5A flush (four daemons in this process); held connections after it: 0"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_carrier_bound_is_set_on_build_and_cleared_on_teardown() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let w = world(&stub, CarrierMode::FiveA).await;
    let on = w.a.settings();
    let mut off = on.clone();
    off.set_gateway_enabled(false);
    // torn down: the bound is None, so B is no target and nothing is held for it
    w.a.write(&off);
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(&w.ma, &w.mb, "while the carrier is off").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        w.a.forward_rows().await,
        0,
        "no carrier target without the bound"
    );
    assert!(stub.requests().is_empty());
    // built again: the bound is back, a new put is held for B and posted
    w.a.write(&on);
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(&w.ma, &w.mb, "with the carrier on").await;
    until(30, "a row for B, posted", || async {
        (w.a.forward_rows().await == 1 && count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1)
            .then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_re_post_rule_never_on_a_flush_once_on_flush_now_and_on_a_since_miss() {
    let _one = SERIAL.lock().await;
    let mut stub = Stub::start(&[]);
    let w = world(&stub, CarrierMode::FiveA).await;
    send(&w.ma, &w.mb, "one").await;
    until(30, "A posted", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    // an ordinary flush (an address change): the drain, nothing posted again
    w.net_a.send(()).unwrap();
    until(10, "the check ran", || async {
        (count(&stub.requests(), |r| r.is_poll(&w.t_ba)) == 3).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(count(&stub.requests(), |r| r.is_post(&w.t_ab)), 1);
    assert_eq!(w.a.reposts(&w.b.id).await, 0);
    // Flush now: the posted, unacknowledged put once more
    let (s, _) = w.a.carrier("flush");
    assert_eq!(s, 202);
    until(30, "the re-post", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 2).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.reposts(&w.b.id).await, 1);
    // B reads both (the second answered DUPLICATE), acks; A commits
    w.b.rt().flush();
    w.b.idle().await;
    w.a.rt().check();
    until(30, "A committed", || async {
        (w.a.forward_rows().await == 0).then_some(())
    })
    .await;
    w.a.idle().await;
    assert!(
        w.a.settings().drain_cursor(&w.t_ba).is_some(),
        "A's cursor saved"
    );
    // a second message posted; then the server loses its cache (a restart)
    send(&w.ma, &w.mb, "two").await;
    until(30, "A posted two", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 3).then_some(())
    })
    .await;
    w.a.idle().await;
    let asked = w.a.rt().stats().reposts_asked;
    stub.restart();
    let n = stub.requests().len();
    // A's next check: since=<id> misses (400), since=all re-reads, and the put is posted again
    w.a.rt().check();
    until(30, "the since-miss re-post", || async {
        (count(&stub.requests()[n..], |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    let after = &stub.requests()[n..];
    assert!(
        after[0].is_poll(&w.t_ba) && after[0].status == 400,
        "{after:?}"
    );
    assert!(after[1].is_poll(&w.t_ba) && after[1].path.contains("since=all"));
    assert_eq!(w.a.rt().stats().reposts_asked, asked + 1);
    // and B gets it from the new server
    w.b.rt().flush();
    w.b.idle().await;
    w.a.rt().check();
    until(30, "two committed", || async {
        (w.a.forward_rows().await == 0).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_413_returns_the_row_and_a_429_keeps_it() {
    let _one = SERIAL.lock().await;
    // 413: the server takes no message this large; the row has no other target: refused
    let stub = Stub::start(&["--message-limit", "64"]);
    let w = world(&stub, CarrierMode::FiveA).await;
    let refused = w.a.counters().await.forward_refused;
    send(&w.ma, &w.mb, "too large for this server").await;
    until(30, "the 413", || async {
        stub.requests()
            .iter()
            .any(|r| r.is_post(&w.t_ab) && r.status == 413)
            .then_some(())
    })
    .await;
    until(30, "refused, nothing held", || async {
        (w.a.counters().await.forward_refused == refused + 1 && w.a.forward_rows().await == 0)
            .then_some(())
    })
    .await;
    drop(w);
    drop(stub);
    // 429: one token, taken by the first drain; the post is limited and the row stays
    let stub = Stub::start(&["--burst", "1", "--replenish", "3600"]);
    let w = world(&stub, CarrierMode::FiveA).await;
    send(&w.ma, &w.mb, "limited").await;
    until(30, "the 429", || async {
        stub.requests()
            .iter()
            .any(|r| r.is_post(&w.t_ab) && r.status == 429)
            .then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.forward_rows().await, 1, "Retry keeps the row");
    assert_eq!(w.a.counters().await.forward_refused, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_metered_stop_and_the_licensed_refusal() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    // a 1 kB cap on a marked SSID (always counted: 111 cannot read the SSID)
    let metered = vec![MeteredLink {
        matcher: MeteredMatch::Ssid("Phone".into()),
        daily_cap_bytes: 1_000,
    }];
    let licensed = Arc::new(AtomicBool::new(false));
    let h = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, metered)),
        Some(options(None, licensed.clone())),
    )
    .await;
    assert!(h.rt().stats().built);
    let (s, v) = h.carrier("check");
    assert_eq!((s, v["started"].as_bool()), (202, Some(true)));
    until(10, "the health check", || async {
        (stub.requests().len() == 1).then_some(())
    })
    .await;
    h.idle().await;
    let mut checks = 1;
    while !h.rt().metered_cap_reached() {
        assert!(checks < 20, "the bytes are counted");
        assert!(h.rt().check());
        h.idle().await;
        checks += 1;
    }
    // the window is persisted (CLOCK_BOOTTIME seconds and the boot id; never the wall clock)
    let file: Value = serde_json::from_str(&state_file(&h)).unwrap();
    let text = file.to_string();
    assert!(text.contains("boot_id") && text.contains("at_s"), "{text}");
    // past the cap: the routes refuse, and a flush asked by the hook makes no request
    let n = stub.requests().len();
    let (s, v) = h.carrier("flush");
    assert_eq!((s, v["code"].as_str()), (409, Some("metered_cap")), "{v}");
    let (s, v) = h.carrier("check");
    assert_eq!((s, v["code"].as_str()), (409, Some("metered_cap")), "{v}");
    let refused = h.rt().stats().refused;
    assert!(h.rt().check(), "the hook takes the request ...");
    h.idle().await;
    assert_eq!(
        h.rt().stats().refused,
        refused + 1,
        "... and refuses the flush"
    );
    assert_eq!(stub.requests().len(), n, "no request past the cap");
    // the licensed board: a hard block, no request
    let h2 = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, licensed.clone())),
    )
    .await;
    licensed.store(true, Ordering::SeqCst);
    let (s, v) = h2.carrier("check");
    assert_eq!(
        (s, v["code"].as_str()),
        (409, Some("licensed_board")),
        "{v}"
    );
    assert!(h2.rt().flush());
    h2.idle().await;
    assert_eq!(h2.rt().stats().refused, 1);
    assert_eq!(stub.requests().len(), n);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_frame_from_anyone_but_the_pair_is_dropped_and_counted() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let off = Arc::new(AtomicBool::new(false));
    let a = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off.clone())),
    )
    .await;
    let b = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off)),
    )
    .await;
    pair_carrier(&a, &b).await;
    let (_, t_ba) = topics(&a, &b);
    // someone who learnt the topic posts a batch: a frame no hub sealed, and one too short
    let forged = vec![0x5au8; 400];
    let short = vec![1u8; 3];
    let body = ntfy::encode_batch(&[&forged, &short]).unwrap();
    let agent = ureq::Agent::new_with_defaults();
    let r = agent
        .post(&format!("{}/{t_ba}", stub.url()))
        .content_type("text/plain")
        .send(body.as_str())
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let dropped = a.counters().await.dropped;
    assert!(a.rt().check());
    a.idle().await;
    assert_eq!(
        a.counters().await.dropped,
        dropped + 1,
        "failed pair_mac: dropped"
    );
    assert_eq!(a.rt().dropped(), 1, "no packet that short: dropped here");
    // the cursor moved past them (saved: the fabric took the batch)
    assert!(a.settings().drain_cursor(&t_ba).is_some());
    let n = stub.requests().len();
    assert!(a.rt().check());
    a.idle().await;
    let last = stub.requests()[n..].to_vec();
    assert_eq!(last.len(), 1);
    assert!(!last[0].path.contains("since=all"), "{last:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_b_holds_one_stream_and_posts_once_per_forward_event() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "1"]);
    let w = world(&stub, CarrierMode::FiveB).await;
    // A holds topic(B→A) on its one named thread
    until(10, "A holds the stream", || async {
        (w.a.rt().held() == Some(w.b.id) && threads_named(ntfy::THREAD_5B) == 1).then_some(())
    })
    .await;
    until(10, "the stream is open", || async {
        stub.requests()
            .iter()
            .any(|r| r.method == "GET" && r.topic() == w.t_ba && !r.path.contains("poll=1"))
            .then_some(())
    })
    .await;
    let held = held_connections(stub.port);
    // a Forward event: one post, no poll by A
    send(&w.ma, &w.mb, "held").await;
    until(30, "A posted", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(count(&stub.requests(), |r| r.is_poll(&w.t_ba)), 0);
    assert_eq!(w.a.forward_rows().await, 1);
    // B (5A) reads it and acks; the ack reaches A on the held stream: committed, no poll
    w.b.rt().flush();
    w.b.idle().await;
    until(30, "A committed from the stream", || async {
        (w.a.forward_rows().await == 0).then_some(())
    })
    .await;
    assert_eq!(count(&stub.requests(), |r| r.is_poll(&w.t_ba)), 0);
    assert_eq!(threads_named(ntfy::THREAD_5B), 1, "one 5B thread");
    eprintln!(
        "D11 record: 5B threads 1 ({}), held connections at the stub {held}",
        ntfy::THREAD_5B
    );
    // off: the thread ends (within the read timeout, 3 × keepalive)
    let mut off = w.a.settings();
    off.set_gateway_enabled(false);
    w.a.write(&off);
    until(10, "the 5B thread ended", || async {
        (threads_named(ntfy::THREAD_5B) == 0).then_some(())
    })
    .await;
    assert!(!w.a.rt().holding());
}

// ---------------------------------------------------------------- review fixes (D11)

/// A loopback TCP proxy to `to` that holds each new connection [`SlowProxy::delay_ms`] before
/// it connects upstream (a slow server). Each connection's threads end with it.
struct SlowProxy {
    port: u16,
    delay_ms: Arc<AtomicU64>,
    accepted: Arc<AtomicU64>,
}

impl SlowProxy {
    fn start(to: u16) -> SlowProxy {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let delay_ms = Arc::new(AtomicU64::new(0));
        let accepted = Arc::new(AtomicU64::new(0));
        let (d, a) = (delay_ms.clone(), accepted.clone());
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(c) = c else { continue };
                a.fetch_add(1, Ordering::SeqCst);
                let ms = d.load(Ordering::SeqCst);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(ms));
                    let Ok(up) = TcpStream::connect(("127.0.0.1", to)) else {
                        return;
                    };
                    let (Ok(mut c_in), Ok(mut up_out)) = (c.try_clone(), up.try_clone()) else {
                        return;
                    };
                    let t = std::thread::spawn(move || {
                        let _ = std::io::copy(&mut c_in, &mut up_out);
                        let _ = up_out.shutdown(Shutdown::Write);
                    });
                    let (mut c_out, mut up_in) = (c, up);
                    let _ = std::io::copy(&mut up_in, &mut c_out);
                    let _ = c_out.shutdown(Shutdown::Both);
                    let _ = t.join();
                });
            }
        });
        SlowProxy {
            port,
            delay_ms,
            accepted,
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

fn ssid_cap(cap: u64) -> Vec<MeteredLink> {
    vec![MeteredLink {
        matcher: MeteredMatch::Ssid("Phone".into()),
        daily_cap_bytes: cap,
    }]
}

/// A held stream (5B) of A on topic(B→A) is open at the stub.
async fn a_holds(stub: &Stub, w: &World) {
    until(10, "A holds the stream", || async {
        (w.a.rt().held() == Some(w.b.id) && threads_named(ntfy::THREAD_5B) == 1).then_some(())
    })
    .await;
    until(10, "the stream is open", || async {
        stub.requests()
            .iter()
            .any(|r| r.method == "GET" && r.topic() == w.t_ba && !r.path.contains("poll=1"))
            .then_some(())
    })
    .await;
}

fn streams_on(stub: &Stub, topic: &str) -> usize {
    count(&stub.requests(), |r| {
        r.method == "GET" && r.topic() == topic && !r.path.contains("poll=1")
    })
}

/// Review finding 1: the held stream is carrier traffic inside the metered budget (§12, §14
/// hard rule 4): it stops at the cap (its bytes counted though not yet saved), opens no new
/// connection past it, and is held again once a raised cap is consented.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_b_stops_at_the_metered_cap_and_holds_again_when_it_is_raised() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "1"]);
    let w = world_with(&stub, CarrierMode::FiveB, ssid_cap(1_500), |_| {}).await;
    until(10, "A holds the stream", || async {
        (w.a.rt().held() == Some(w.b.id)).then_some(())
    })
    .await;
    // keepalives alone move bytes: the stream stops at the cap, the thread ends
    until(30, "the stream stopped at the cap", || async {
        (w.a.rt().metered_cap_reached()
            && w.a.rt().held().is_none()
            && threads_named(ntfy::THREAD_5B) == 0)
            .then_some(())
    })
    .await;
    until(
        3,
        "what it moved is saved without another event",
        || async { (saved(&w.a) == w.a.rt().carrier_stats().unwrap().wire_bytes).then_some(()) },
    )
    .await;
    let n = streams_on(&stub, &w.t_ba);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(streams_on(&stub, &w.t_ba), n, "no reconnect past the cap");
    assert_eq!(threads_named(ntfy::THREAD_5B), 0);
    // the cap raised and consented: the same carrier holds again
    let mut s = w.a.settings();
    s.set_metered(ssid_cap(100_000_000)).unwrap();
    let c = consent::carrier_enable_for(&s).unwrap();
    s.set_consent_hash(ConsentKind::CarrierEnable, Some(&c.hash))
        .unwrap();
    w.a.write(&s);
    until(10, "held again", || async {
        (w.a.rt().held() == Some(w.b.id)
            && threads_named(ntfy::THREAD_5B) == 1
            && streams_on(&stub, &w.t_ba) > n)
            .then_some(())
    })
    .await;
    assert_eq!(w.a.rt().stats().builds, 1, "no rebuild");
}

/// Integrated review (V10), carrier 9: the gateway off and on again at once never runs two 5B
/// threads or two held streams, and the rebuilt carrier holds as soon as the old thread ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_b_off_then_on_never_holds_two_streams() {
    let _one = SERIAL.lock().await;
    // a silent server: nothing but the switch ends a held read before its 3 s timeout
    let stub = Stub::start(&["--keepalive", "0"]);
    let w = world(&stub, CarrierMode::FiveB).await;
    a_holds(&stub, &w).await;
    let on = w.a.settings();
    let mut off = on.clone();
    off.set_gateway_enabled(false);
    for _ in 0..3 {
        let n = streams_on(&stub, &w.t_ba);
        w.a.write(&off);
        w.a.write(&on);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while streams_on(&stub, &w.t_ba) == n {
            // a thread that gave its slot back is listed until the kernel has reaped it: two that
            // stay two are the defect
            let gone_by = tokio::time::Instant::now() + Duration::from_millis(500);
            while threads_named(ntfy::THREAD_5B) > 1 {
                assert!(tokio::time::Instant::now() < gone_by, "one 5B thread");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the new stream opens once the old thread ended"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(w.a.rt().held(), Some(w.b.id));
        until(1, "one 5B thread", || async {
            (threads_named(ntfy::THREAD_5B) == 1).then_some(())
        })
        .await;
    }
    w.a.write(&off);
    until(2, "off: no thread", || async {
        (threads_named(ntfy::THREAD_5B) == 0 && !w.a.rt().holding()).then_some(())
    })
    .await;
}

/// Review finding 2: a held stream's (re)connect is a check (§3.2 (b)): the row clears its error
/// when the stream is open again, with no frame and no Check now.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_b_reports_a_reconnect_as_a_check() {
    let _one = SERIAL.lock().await;
    let mut stub = Stub::start(&["--keepalive", "1"]);
    let w = world(&stub, CarrierMode::FiveB).await;
    // the `gateway` row is a process static: the members configured it last; A's settings now
    gateway::apply(&w.a.fabric, &w.a.settings());
    gateway::refresh();
    assert!(gateway::facts().configured);
    a_holds(&stub, &w).await;
    // the server restarts: the stream drops (an error), then reconnects (a check, answered)
    stub.restart();
    until(10, "the drop is recorded", || async {
        gateway::facts().error.is_some().then_some(())
    })
    .await;
    until(20, "the reconnect is a check", || async {
        let f = gateway::facts();
        (f.answered == Some(true) && f.error.is_none()).then_some(())
    })
    .await;
    assert_eq!(threads_named(ntfy::THREAD_5B), 1);
}

/// Review finding 3: the stream dropped for another pair is held again once its thread ended
/// (one held stream per carrier), not refused and forgotten.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_b_holds_the_next_pair_after_an_unpair() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "1"]);
    let off = Arc::new(AtomicBool::new(false));
    let a = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveB, vec![])),
        Some(options(None, off.clone())),
    )
    .await;
    let b = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off.clone())),
    )
    .await;
    let c = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off)),
    )
    .await;
    pair_carrier(&a, &b).await;
    until(10, "A holds B", || async {
        (a.rt().held() == Some(b.id) && threads_named(ntfy::THREAD_5B) == 1).then_some(())
    })
    .await;
    pair_carrier(&a, &c).await;
    let (_, t_ca) = topics(&a, &c);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.rt().held(), Some(b.id), "the first pair stays held");
    pair::unpair(&a.fabric, &Arc::new(PairAttempts::default()), b.id)
        .await
        .unwrap();
    until(15, "A holds C", || async {
        (a.rt().held() == Some(c.id)
            && threads_named(ntfy::THREAD_5B) == 1
            && streams_on(&stub, &t_ca) == 1)
            .then_some(())
    })
    .await;
}

/// Review finding 4: before every flush in a round, the bytes of the pairs flushed before it
/// count (not yet saved): the cap reached by the first pair's flush stops the second.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cap_reached_by_one_pair_stops_the_next_in_the_same_round() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let off = Arc::new(AtomicBool::new(false));
    let a = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, ssid_cap(100))),
        Some(options(None, off.clone())),
    )
    .await;
    let b = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off.clone())),
    )
    .await;
    let c = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off)),
    )
    .await;
    pair_carrier(&a, &b).await;
    pair_carrier(&a, &c).await;
    let (_, t_ba) = topics(&a, &b);
    let (_, t_ca) = topics(&a, &c);
    assert!(!a.rt().metered_cap_reached());
    let refused = a.rt().stats().refused;
    assert!(a.rt().check());
    a.idle().await;
    let polls = count(&stub.requests(), |r| r.is_poll(&t_ba) || r.is_poll(&t_ca));
    assert_eq!(polls, 1, "{:?}", stub.requests());
    assert_eq!(a.rt().stats().refused, refused + 1);
    assert!(a.rt().metered_cap_reached());
}

/// Review finding 5: cursors of topics no carrier pair reads are removed, so a file full of
/// dead topics never stops the live one being saved (nor the metered count).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dead_drain_cursors_are_pruned_and_never_stop_the_live_one() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let w = world_with(&stub, CarrierMode::FiveA, vec![], |s| {
        for i in 0..rs::MAX_DRAIN_TOPICS {
            let t = ntfy::topic(
                &[i as u8 + 1; 32],
                &NodeId::from([1; 32]),
                &NodeId::from([2; 32]),
            );
            s.set_drain_cursor(&t, Some("abcdefABCDEF")).unwrap();
        }
    })
    .await;
    assert_eq!(w.a.settings().drain_cursors().count(), rs::MAX_DRAIN_TOPICS);
    send(&w.ma, &w.mb, "past the dead topics").await;
    until(30, "A posted", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    w.b.rt().flush();
    w.b.idle().await;
    w.a.rt().check();
    until(30, "A committed on the ack", || async {
        (w.a.forward_rows().await == 0).then_some(())
    })
    .await;
    w.a.idle().await;
    let s = w.a.settings();
    assert!(s.drain_cursor(&w.t_ba).is_some(), "{}", state_file(&w.a));
    assert_eq!(s.drain_cursors().count(), 1, "only the live topic is kept");
}

/// Review finding 6: switching the gateway off stops a round in flight: the pairs after the one
/// in flight are not drained, nothing more is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_teardown_stops_the_round_in_flight() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let proxy = SlowProxy::start(stub.port);
    let off = Arc::new(AtomicBool::new(false));
    let a = node(
        true,
        Some(carrier_on(&proxy.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off.clone())),
    )
    .await;
    let b = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off.clone())),
    )
    .await;
    let c = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off)),
    )
    .await;
    pair_carrier(&a, &b).await;
    pair_carrier(&a, &c).await;
    assert_eq!(proxy.accepted.load(Ordering::SeqCst), 0);
    // a slow server: Check now drains B, then C; B's drain is in flight when the switch goes off
    proxy.delay_ms.store(1_500, Ordering::SeqCst);
    assert!(a.rt().check());
    until(30, "A's first drain is in flight", || async {
        (proxy.accepted.load(Ordering::SeqCst) >= 1).then_some(())
    })
    .await;
    let mut gw_off = a.settings();
    gw_off.set_gateway_enabled(false);
    a.write(&gw_off);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(
        proxy.accepted.load(Ordering::SeqCst),
        1,
        "no request after the teardown: {:?}",
        stub.requests()
    );
}

/// Review finding 7: a failed drain is no flush: the row's `last_flush_ago_s` is not reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_drain_records_no_flush() {
    let _one = SERIAL.lock().await;
    let mut stub = Stub::start(&[]);
    // two hubs and no member: the `gateway` row (a process static) is configured by a hub last
    let off = Arc::new(AtomicBool::new(false));
    let a = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off.clone())),
    )
    .await;
    let b = node(
        true,
        Some(carrier_on(&stub.url(), CarrierMode::FiveA, vec![])),
        Some(options(None, off)),
    )
    .await;
    pair_carrier(&a, &b).await;
    let w = (a, b);
    stub.kill();
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    assert!(w.0.rt().check());
    w.0.idle().await;
    let f = gateway::facts();
    assert!(f.error.is_some(), "the check failed: {f:?}");
    assert!(
        f.last_flush_ago_s.is_none_or(|s| s >= 1),
        "no flush recorded: {f:?}"
    );
}

/// Review finding 8: the carrier's write of `relay.json` and of the settings cell waits for the
/// cell's write lock (a PATCH holds it), so the cell never goes back to an older snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_carrier_writes_the_settings_under_the_cells_write_lock() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let off = Arc::new(AtomicBool::new(false));
    let h = node(
        true,
        Some(carrier_on(
            &stub.url(),
            CarrierMode::FiveA,
            ssid_cap(100_000_000),
        )),
        Some(options(None, off)),
    )
    .await;
    let cell = relay7::cell(&h.api);
    let held = cell.write_lock().await;
    assert!(h.rt().check());
    until(10, "the health check", || async {
        (stub.requests().len() == 1).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!state_file(&h).contains("at_s"), "{}", state_file(&h));
    assert!(!h.rt().idle(), "the round waits for the lock");
    drop(held);
    h.idle().await;
    assert!(state_file(&h).contains("at_s"), "{}", state_file(&h));
    assert_ne!(h.settings().metered_window(), &rs::MeteredWindow::default());
}

/// Review finding 9: a held frame the fabric did not take is read again (the stream held again
/// from the last commit), and the cursor is saved afterwards; nothing stays stuck.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_frame_not_taken_is_read_again() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "1"]);
    let w = world(&stub, CarrierMode::FiveB).await;
    a_holds(&stub, &w).await;
    send(&w.ma, &w.mb, "held").await;
    until(30, "A posted", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.forward_rows().await, 1);
    // the next frame A's stream reads is refused by the hand-off once
    w.a.rt().fail_next_inbound(1);
    w.b.rt().flush();
    w.b.idle().await;
    until(30, "A committed on the re-read ack", || async {
        (w.a.forward_rows().await == 0).then_some(())
    })
    .await;
    until(10, "A's cursor saved", || async {
        w.a.settings().drain_cursor(&w.t_ba).is_some().then_some(())
    })
    .await;
    until(10, "held again", || async {
        (w.a.rt().held() == Some(w.b.id) && threads_named(ntfy::THREAD_5B) == 1).then_some(())
    })
    .await;
    assert!(
        streams_on(&stub, &w.t_ba) >= 2,
        "held again from the commit"
    );
}

// ---------------------------------------------------------------- the lab's findings (S3)

/// The `gateway` row (a process static) follows `n`'s settings: a member started last left its
/// own there.
fn row_of(n: &Node) {
    gateway::apply(&n.fabric, &n.settings());
    gateway::refresh();
    assert!(gateway::facts().configured);
}

const TOKEN_REFUSED: &str = "The carrier refused the token.";

/// Lab S3, finding 1 (§5.9): a token revoked while a 5B stream is held (the server closes no
/// open stream) keeps the rows a post carried, says so in the `gateway` row, and no post follows
/// until a person asks again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_token_keeps_the_rows_and_posts_nothing_until_a_person_asks() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens");
    std::fs::write(&tokens, "tk_pair_ab\n").unwrap();
    let stub = Stub::start(&["--keepalive", "1", "--token-file", tokens.to_str().unwrap()]);
    let w = world_with(&stub, CarrierMode::FiveB, vec![], |s| {
        s.set_ntfy_token(Some(Zeroizing::new("tk_pair_ab".into())))
            .unwrap();
    })
    .await;
    row_of(&w.a);
    a_holds(&stub, &w).await;
    std::fs::write(&tokens, "tk_other\n").unwrap();
    send(&w.ma, &w.mb, "one").await;
    let posts = || count(&stub.requests(), |r| r.is_post(&w.t_ab));
    until(30, "the 401", || async { (posts() == 1).then_some(()) }).await;
    w.a.idle().await;
    assert_eq!(w.a.forward_rows().await, 1, "a refused token keeps the row");
    assert_eq!(w.a.counters().await.forward_refused, 0);
    assert_eq!(gateway::facts().error.as_deref(), Some(TOKEN_REFUSED));
    // a wrong token does not hammer the server: another message, an address change
    send(&w.ma, &w.mb, "two").await;
    until(30, "the second row", || async {
        (w.a.forward_rows().await == 2).then_some(())
    })
    .await;
    w.net_a.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    w.a.idle().await;
    assert_eq!(posts(), 1, "no post with a refused token");
    assert_eq!(
        gateway::facts().error.as_deref(),
        Some(TOKEN_REFUSED),
        "an answer elsewhere clears nothing"
    );
    // the token is accepted again and a person presses Check now: both rows go
    std::fs::write(&tokens, "tk_pair_ab\n").unwrap();
    let (s, _) = w.a.carrier("check");
    assert_eq!(s, 202);
    until(30, "posted", || async {
        stub.requests()
            .iter()
            .any(|r| r.is_post(&w.t_ab) && r.status == 200)
            .then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(posts(), 2, "one batch");
    assert_eq!(w.a.forward_rows().await, 2, "posted, not committed");
    assert_eq!(gateway::facts().error, None);
}

/// A's posts to `topic(A→B)` as the stub's access log has them: (monotonic seconds, status).
fn posts_at(log: &std::path::Path, topic: &str) -> Vec<(f64, u64)> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["m"] == "POST" && v["p"] == format!("/{topic}"))
        .filter_map(|v| Some((v["t"].as_f64()?, v["s"].as_u64()?)))
        .collect()
}

/// Lab S3, finding 2 (§5.9): what a server that was away refused goes when the held stream is
/// accepted again, with no event at this hub (its own wake is minutes away here).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_b_posts_what_is_owed_when_the_stream_opens_again() {
    let _one = SERIAL.lock().await;
    let mut stub = Stub::start(&["--keepalive", "1"]);
    let long = Duration::from_secs(600);
    let w = world_of(
        &stub,
        carrier_on(&stub.url(), CarrierMode::FiveB, vec![]),
        |o| o.retry_held = (long, long),
    )
    .await;
    a_holds(&stub, &w).await;
    stub.kill();
    send(&w.ma, &w.mb, "while the server is away").await;
    until(30, "the row, not posted", || async {
        (w.a.forward_rows().await == 1 && w.a.rt().stats().waiting == 1).then_some(())
    })
    .await;
    stub.spawn(stub.port);
    until(30, "posted", || async {
        stub.requests()
            .iter()
            .any(|r| r.is_post(&w.t_ab) && r.status == 200)
            .then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(count(&stub.requests(), |r| r.is_post(&w.t_ab)), 1);
    assert_eq!(w.a.rt().stats().waiting, 0, "nothing owed: no timer");
}

/// Lab S3, finding 2: a 429 is tried again on the daemon's own wake, not before the back-off,
/// until it is taken; then nothing is owed and there is no timer and no request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_429_is_tried_again_after_the_back_off_and_only_while_owed() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("access");
    // one token, taken by the held stream; the next is there 3 s later
    let stub = Stub::start(&[
        "--burst",
        "1",
        "--replenish",
        "3",
        "--keepalive",
        "1",
        "--access-log",
        log.to_str().unwrap(),
    ]);
    let w = world_of(
        &stub,
        carrier_on(&stub.url(), CarrierMode::FiveB, vec![]),
        |o| o.retry_held = (Duration::from_millis(500), Duration::from_secs(2)),
    )
    .await;
    a_holds(&stub, &w).await;
    assert_eq!(w.a.rt().stats().waiting, 0, "an idle hub has no timer");
    // the token of the wait for the stream, if one is back by now
    let _ = ureq::Agent::new_with_defaults()
        .get(&format!("{}/drain/json?poll=1", stub.url()))
        .call();
    send(&w.ma, &w.mb, "limited").await;
    let posts = until(30, "posted", || async {
        let p = posts_at(&log, &w.t_ab);
        p.last().is_some_and(|(_, s)| *s == 200).then_some(p)
    })
    .await;
    w.a.idle().await;
    assert!(
        posts.len() >= 2 && posts[0].1 == 429,
        "the 429, then the daemon's own tries: {posts:?}"
    );
    for (i, p) in posts.windows(2).enumerate() {
        let least = [0.5, 1.0, 2.0][i.min(2)];
        assert!(p[1].0 - p[0].0 >= least - 0.01, "try {i}: {posts:?}");
    }
    // posted, unacknowledged: owed no more, so no timer and no request
    assert_eq!(w.a.forward_rows().await, 1);
    assert_eq!(w.a.rt().stats().waiting, 0);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(posts_at(&log, &w.t_ab).len(), posts.len(), "no re-post");
}

/// Lab S3, finding 2: a 429's `Retry-After` is waited out, by the wake and by the events
/// meanwhile; a person's request is not held back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_after_is_waited_out() {
    let _one = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("access");
    let stub = Stub::start(&[
        "--burst",
        "1",
        "--replenish",
        "3600",
        "--retry-after",
        "3",
        "--keepalive",
        "1",
        "--access-log",
        log.to_str().unwrap(),
    ]);
    let w = world_of(
        &stub,
        carrier_on(&stub.url(), CarrierMode::FiveB, vec![]),
        |o| o.retry_held = (Duration::from_millis(100), Duration::from_millis(200)),
    )
    .await;
    a_holds(&stub, &w).await;
    send(&w.ma, &w.mb, "one").await;
    until(30, "the 429", || async {
        (posts_at(&log, &w.t_ab).len() == 1).then_some(())
    })
    .await;
    send(&w.ma, &w.mb, "two").await;
    let posts = until(30, "the wake's try", || async {
        let p = posts_at(&log, &w.t_ab);
        (p.len() == 2).then_some(p)
    })
    .await;
    assert!(posts[1].0 - posts[0].0 >= 2.99, "{posts:?}");
    assert_eq!(w.a.forward_rows().await, 2);
    assert_eq!(w.a.carrier("flush").0, 202);
    until(2, "a person's flush", || async {
        (posts_at(&log, &w.t_ab).len() == 3).then_some(())
    })
    .await;
}

/// Lab S3, finding 2: 5A tries again on its own, longer, wake (the drain that found no server is
/// a `Retry` too), only while something is owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_a_tries_again_only_while_owed() {
    let _one = SERIAL.lock().await;
    let mut stub = Stub::start(&[]);
    let w = world_of(
        &stub,
        carrier_on(&stub.url(), CarrierMode::FiveA, vec![]),
        |o| o.retry_5a = (Duration::from_millis(800), Duration::from_secs(2)),
    )
    .await;
    stub.kill();
    // nothing owed: a check that fails arms nothing
    assert!(w.a.rt().check());
    w.a.idle().await;
    assert_eq!(w.a.rt().stats().waiting, 0);
    send(&w.ma, &w.mb, "while the server is away").await;
    until(30, "the row, a wake armed", || async {
        (w.a.forward_rows().await == 1 && w.a.rt().stats().waiting == 1).then_some(())
    })
    .await;
    stub.spawn(stub.port);
    until(30, "posted on the wake", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.rt().stats().waiting, 0, "posted: no timer");
    let n = stub.requests().len();
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert_eq!(stub.requests().len(), n, "nothing owed: no request");
}

/// Lab S3, finding 2: a sign-in page that answers for the server (a redirect) is not the server:
/// the row waits for the wake, not for an unrelated event, and goes once the server answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_a_tries_again_after_an_answer_that_is_not_the_servers() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let front = Front::of(&stub);
    let w = world_of(
        &stub,
        carrier_on(&front.url(), CarrierMode::FiveA, vec![]),
        |o| o.retry_5a = (Duration::from_millis(800), Duration::from_secs(2)),
    )
    .await;
    front.answers("", SIGN_IN);
    send(&w.ma, &w.mb, "behind a sign-in page").await;
    until(30, "the row, a wake armed", || async {
        (w.a.forward_rows().await == 1 && w.a.rt().stats().waiting == 1).then_some(())
    })
    .await;
    front.passes();
    until(30, "posted on the wake", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.rt().stats().waiting, 0, "posted: no timer");
}

const NOT_NTFY: &str = "The answer was not an ntfy server's: a wrong address, or a sign-in page.";

/// Lab S3, finding 2, inbound: one answer that is not the server's does not end the held stream.
/// It comes back on its own back-off, and what the far hub posted meanwhile is read with no
/// event at this hub.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_held_stream_comes_back_after_an_answer_that_is_not_the_servers() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "1"]);
    let front = Front::of(&stub);
    let sa = carrier_on(&front.url(), CarrierMode::FiveB, vec![]);
    let w = world_of(&stub, sa, |_| {}).await;
    row_of(&w.a);
    a_holds(&stub, &w).await;
    front.answers("", SIGN_IN);
    until(30, "the row says so", || async {
        (gateway::facts().error.as_deref() == Some(NOT_NTFY)).then_some(())
    })
    .await;
    assert!(!front.answered("GET").is_empty());
    assert_eq!(w.a.rt().stats().waiting, 0, "nothing owed: no wake");
    front.passes();
    send(&w.mb, &w.ma, "from the far hub").await;
    until(30, "A read it and answered", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) >= 1).then_some(())
    })
    .await;
    assert_eq!(w.a.rt().held(), Some(w.b.id));
    assert_eq!(threads_named(ntfy::THREAD_5B), 1);
    assert_eq!(gateway::facts().error, None);
}

/// §5.9: the back-off such an answer grows is not waited out when a person asks, or when the
/// address changes: the stream tries once at once. Once only: a neighbour can change the address
/// as often as they like (security.md S5), and each try is a connection over the owner's plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_press_or_an_address_change_buys_the_held_stream_one_try() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "1"]);
    let front = Front::of(&stub);
    let sa = carrier_on(&front.url(), CarrierMode::FiveB, vec![]);
    let w = world_of(&stub, sa, |o| {
        o.net_wait = (Duration::from_secs(600), Duration::from_secs(900));
    })
    .await;
    a_holds(&stub, &w).await;
    front.answers("", SIGN_IN);
    // 0.5, 1, 2, 4 s between them: the next is 8 s away, the ones after it 16 and 32 s
    until(40, "a long back-off", || async {
        (front.dials() >= 4).then_some(())
    })
    .await;
    assert_eq!(front.dials(), 4);
    for _ in 0..20 {
        w.net_a.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(front.dials(), 5, "twenty changes of the address");
    assert_eq!(w.a.carrier("check").0, 202);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(front.dials(), 6, "a press: the back-off did not start over");
    front.passes();
    assert_eq!(w.a.carrier("check").0, 202);
    until(4, "held again", || async {
        (w.a.rt().held() == Some(w.b.id) && gateway::facts().error.is_none()).then_some(())
    })
    .await;
    assert_eq!(threads_named(ntfy::THREAD_5B), 1, "the same stream");
}

/// §5.9: an address that answers but is no ntfy server may never be one: the held pair's wake
/// grows past its own bound, to the 5A one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_that_is_not_the_servers_is_asked_less_and_less() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "1"]);
    let front = Front::of(&stub);
    let ms = Duration::from_millis;
    let sa = carrier_on(&front.url(), CarrierMode::FiveB, vec![]);
    let w = world_of(&stub, sa, |o| {
        o.retry_held = (ms(100), ms(200));
        o.retry_5a = (ms(100), ms(60_000));
    })
    .await;
    a_holds(&stub, &w).await;
    front.answers("", SIGN_IN);
    send(&w.ma, &w.mb, "to a wrong address").await;
    let posts = until(30, "five tries", || async {
        let p = front.answered("POST");
        (p.len() >= 5).then_some(p)
    })
    .await;
    for (i, p) in posts.windows(2).enumerate().take(4) {
        assert!(p[1] - p[0] >= ms(100 << i), "try {i}: {:?}", p[1] - p[0]);
    }
}

/// §5.9: an ack whose post the server did not take is owed as a put is: it goes on the wake, and
/// the far hub's row commits with no re-post.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ack_the_server_did_not_take_goes_on_the_wake() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "1"]);
    let front = Front::of(&stub);
    let sa = carrier_on(&front.url(), CarrierMode::FiveB, vec![]);
    let w = world_of(&stub, sa, |o| {
        o.retry_held = (Duration::from_millis(300), Duration::from_secs(1));
    })
    .await;
    a_holds(&stub, &w).await;
    // the member is away: its hub owes the far one the ack and nothing else
    w.ma.fabric.shutdown().await;
    front.answers("POST", LIMITED);
    send(&w.mb, &w.ma, "for a member that is away").await;
    until(30, "the ack refused, and tried again", || async {
        (front.answered("POST").len() >= 2).then_some(())
    })
    .await;
    assert_eq!(w.a.forward_rows().await, 0, "no put is owed");
    front.passes();
    let acks = || count(&stub.requests(), |r| r.is_post(&w.t_ab));
    until(30, "the ack posted", || async {
        (acks() == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.rt().stats().waiting, 0, "posted: no timer");
    assert!(w.b.rt().check());
    until(30, "B's row committed", || async {
        (w.b.forward_rows().await == 0).then_some(())
    })
    .await;
    assert_eq!(w.b.reposts(&w.a.id).await, 0);
    assert_eq!(acks(), 1, "posted once");
}

/// §5.9, §3.4: a `Retry-After` holds back the Termux poll that sees no network change (it is the
/// daemon's own timer), also while nothing is owed; a message that comes meanwhile goes after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_termux_poll_waits_out_a_retry_after() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let front = Front::of(&stub);
    let sa = carrier_on(&front.url(), CarrierMode::FiveA, vec![]);
    let w = world_of(&stub, sa, |o| {
        o.netwatch = Some(blind_watch(Duration::from_millis(30)));
        o.retry_5a = (Duration::from_millis(100), Duration::from_millis(200));
    })
    .await;
    until(30, "the poll asks", || async {
        (count(&stub.requests(), |r| r.is_poll(&w.t_ba)) >= 2).then_some(())
    })
    .await;
    front.answers("GET", LIMITED_4_S);
    let asked = || front.answered("GET");
    let first = until(30, "the 429", || async { asked().first().copied() }).await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert_eq!(asked().len(), 1, "three polls later");
    send(&w.ma, &w.mb, "meanwhile").await;
    until(2, "a wake armed for it", || async {
        (w.a.rt().stats().waiting == 1).then_some(())
    })
    .await;
    let next = until(30, "asked again", || async { asked().get(1).copied() }).await;
    assert!(next - first >= Duration::from_millis(3_990));
}

/// Lab S3, finding 2: on a metered link 5A never tries on its own; the next event does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_a_never_wakes_on_a_metered_link() {
    let _one = SERIAL.lock().await;
    let mut stub = Stub::start(&[]);
    let short = Duration::from_millis(200);
    let w = world_of(
        &stub,
        carrier_on(&stub.url(), CarrierMode::FiveA, ssid_cap(100_000_000)),
        |o| o.retry_5a = (short, short),
    )
    .await;
    stub.kill();
    send(&w.ma, &w.mb, "on a phone's plan").await;
    until(30, "the row", || async {
        (w.a.forward_rows().await == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.rt().stats().waiting, 0);
    stub.spawn(stub.port);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(stub.requests().is_empty(), "{:?}", stub.requests());
    w.net_a.send(()).unwrap();
    until(30, "posted on the event", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
}

/// Lab S3, finding 2: a backlog longer than one `forward_take` goes out whole on the one event
/// that opens the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backlog_longer_than_one_take_goes_out_whole() {
    let _one = SERIAL.lock().await;
    let mut stub = Stub::start(&["--burst", "5000", "--replenish", "0.01"]);
    let w = world(&stub, CarrierMode::FiveA).await;
    stub.kill();
    let all = TAKE_MAX as u64 + 4;
    for i in 0..all {
        send(&w.ma, &w.mb, &format!("backlog {i}")).await;
    }
    until(60, "the rows", || async {
        (w.a.forward_rows().await == all).then_some(())
    })
    .await;
    w.a.idle().await;
    stub.spawn(stub.port);
    w.net_a.send(()).unwrap();
    let fabric = w.a.fabric.fabric().unwrap();
    until(30, "every row posted", || async {
        (fabric.forward_owed(w.b.id).await.unwrap() == 0).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.reposts(&w.b.id).await, 0, "each posted once");
    assert_eq!(w.a.rt().stats().waiting, 0);
}

/// Lab S3, finding 3: a corrected server, then a corrected topic secret, post what went where
/// nobody reads once more, with no event and no press; a write that corrects nothing asks
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_corrected_setting_posts_again_with_no_event() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let wrong = Stub::start(&[]);
    let w = world_of(
        &stub,
        carrier_on(&wrong.url(), CarrierMode::FiveA, vec![]),
        |_| {},
    )
    .await;
    let posts = |s: &Stub| count(&s.requests(), |r| r.method == "POST");
    send(&w.ma, &w.mb, "to the wrong place").await;
    until(30, "posted at the wrong server", || async {
        (posts(&wrong) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    let n = wrong.requests().len();
    w.a.write(&w.a.settings());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(wrong.requests().len(), n, "nothing corrected, no request");
    // the right server, the topic of a secret the far hub does not have
    let right = carrier_on(&stub.url(), CarrierMode::FiveA, vec![]);
    let mut other = right.clone();
    other
        .set_ntfy_topic_secret(Some(&format!("{}a", "b".repeat(51))))
        .unwrap();
    w.a.write(&other);
    until(30, "posted at the right server", || async {
        (posts(&stub) == 1).then_some(())
    })
    .await;
    assert_eq!(count(&stub.requests(), |r| r.is_post(&w.t_ab)), 0);
    w.a.write(&right);
    until(30, "posted to the pair's topic", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    w.b.rt().check();
    until(30, "the far ack posted", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ba)) >= 1).then_some(())
    })
    .await;
    w.a.rt().check();
    until(30, "committed", || async {
        (w.a.forward_rows().await == 0).then_some(())
    })
    .await;
}

/// The re-post a corrected server owes waits for a round that runs: the first one is refused by a
/// spent cap, or (`busy`) the carrier is replaced by the token's own write while the old server
/// still holds the last request.
async fn the_corrected_server_gets_it(busy: bool) {
    let _one = SERIAL.lock().await;
    let (stub, wrong) = (Stub::start(&[]), Stub::start(&[]));
    let front = Front::of(&wrong);
    let on = |url: &str, cap| carrier_on(url, CarrierMode::FiveA, ssid_cap(cap));
    let w = world_of(&stub, on(&front.url(), 100_000_000), |_| {}).await;
    let posts = |s: &Stub| count(&s.requests(), |r| r.method == "POST");
    send(&w.ma, &w.mb, "to the wrong place").await;
    until(30, "posted at the wrong server", || async {
        (posts(&wrong) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    let write = |mut s: RelaySettings| {
        s.set_metered_window(w.a.settings().metered_window().clone())
            .unwrap();
        w.a.write(&s);
    };
    if busy {
        *front.late.lock().unwrap() = Duration::from_secs(2);
        front.answers("", UNAVAILABLE);
        w.a.rt().check();
        until(10, "a request in flight", || async {
            (!front.answered("GET").is_empty()).then_some(())
        })
        .await;
        write(on(&stub.url(), 100_000_000));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut s = on(&stub.url(), 100_000_000);
        s.set_ntfy_token(Some(Zeroizing::new("tk_pair_ab".into())))
            .unwrap();
        write(s);
    } else {
        write(on(&stub.url(), 100));
        until(10, "refused", || async {
            (w.a.rt().stats().refused >= 1).then_some(())
        })
        .await;
        w.a.idle().await;
        assert!(stub.requests().is_empty(), "{:?}", stub.requests());
        write(on(&stub.url(), 100_000_000));
    }
    until(15, "posted at the right server", || async {
        (posts(&stub) == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    w.a.rt().check();
    w.a.idle().await;
    assert_eq!((posts(&stub), w.a.reposts(&w.b.id).await), (1, 1), "once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_corrected_server_whose_first_round_was_refused_gets_the_re_post_later() {
    the_corrected_server_gets_it(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_corrected_server_followed_by_another_write_gets_the_re_post() {
    the_corrected_server_gets_it(true).await;
}

/// §5.9: in 5A the drain meets the refused token; the settings write that follows a token accepted
/// again sends what waited.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_a_a_settings_write_sends_what_a_refused_token_held() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let front = Front::of(&stub);
    let on = carrier_on(&front.url(), CarrierMode::FiveA, vec![]);
    let w = world_of(&stub, on, |_| {}).await;
    front.answers("", UNAUTHORIZED);
    send(&w.ma, &w.mb, "token revoked").await;
    until(30, "the 401", || async {
        (front.answered("GET").len() == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.rt().stats().waiting, 0, "no wake for a refused token");
    front.passes();
    w.a.write(&w.a.settings());
    until(10, "posted", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
}

/// §5.9, §6.2: while a post waits out its back-off, what a server (or who answers in its place)
/// writes on the held stream buys no request; without a wait a delivery is answered at once
/// (`five_b_holds_one_stream_and_posts_once_per_forward_event`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_b_a_delivery_buys_no_post_past_the_back_off() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&["--keepalive", "1", "--burst", "5000", "--replenish", "0.01"]);
    let front = Front::of(&stub);
    let on = carrier_on(&front.url(), CarrierMode::FiveB, vec![]);
    let w = world_of(&stub, on, |_| {}).await;
    a_holds(&stub, &w).await;
    *front.own.lock().unwrap() = Some(("POST", UNAVAILABLE));
    send(&w.ma, &w.mb, "refused for now").await;
    until(30, "the 503", || async {
        (front.answered("POST").len() == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    assert_eq!(w.a.rt().stats().waiting, 1);
    let before = w.a.rt().dropped();
    let (url, body) = (format!("{}/{}", stub.url(), w.t_ba), [&[0x41u8][..]]);
    let body = ntfy::encode_batch(&body).unwrap();
    let told = tokio::task::spawn_blocking(move || {
        for _ in 0..40 {
            ureq::post(&url).send(&body).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    told.await.unwrap();
    until(10, "every one read", || async {
        (w.a.rt().dropped() == before + 40).then_some(())
    })
    .await;
    w.a.idle().await;
    // at most the one wake (5 s) that may have come meanwhile on a slow machine
    assert!(front.answered("POST").len() <= 2, "the back-off holds");
    *front.own.lock().unwrap() = None;
    until(15, "posted on the wake", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
}

/// §5.9: the gateway switched off and on while a post is in flight that then fails for now: the
/// carrier built since tries it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn off_and_on_while_a_post_is_in_flight_leaves_nothing_behind() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let front = Front::of(&stub);
    let on = carrier_on(&front.url(), CarrierMode::FiveA, vec![]);
    let w = world_of(&stub, on.clone(), |_| {}).await;
    *front.late.lock().unwrap() = Duration::from_secs(2);
    front.answers("POST", UNAVAILABLE);
    send(&w.ma, &w.mb, "in flight").await;
    until(30, "a post in flight", || async {
        (front.answered("POST").len() == 1).then_some(())
    })
    .await;
    let mut off = on.clone();
    off.set_gateway_enabled(false);
    w.a.write(&off);
    tokio::time::sleep(Duration::from_millis(300)).await;
    front.passes();
    w.a.write(&on);
    until(15, "posted by the new one", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    assert_eq!(w.a.rt().stats().builds, 2);
}

/// §5.9: on a metered link 5A never tries again on its own, but what came inside a `Retry-After`
/// had no first try: it gets that one when the wait is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_a_on_a_metered_link_a_message_held_back_gets_its_one_try() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let front = Front::of(&stub);
    let on = carrier_on(&front.url(), CarrierMode::FiveA, ssid_cap(100_000_000));
    let short = Duration::from_millis(200);
    let w = world_of(&stub, on, |o| o.retry_5a = (short, short)).await;
    front.answers("", LIMITED_4_S);
    w.net_a.send(()).unwrap();
    until(30, "the 429", || async {
        (front.answered("GET").len() == 1).then_some(())
    })
    .await;
    let closed = Instant::now();
    w.a.idle().await;
    assert_eq!(w.a.rt().stats().waiting, 0, "nothing owed");
    front.answers("", UNAVAILABLE);
    send(&w.ma, &w.mb, "inside the wait").await;
    until(15, "its one try", || async {
        (front.answered("GET").len() == 2).then_some(())
    })
    .await;
    assert!(closed.elapsed() >= Duration::from_millis(3_500), "waited");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(front.answered("").len(), 2, "one, not one after the other");
    assert_eq!(w.a.rt().stats().waiting, 0);
}

/// §5.9 re-post trigger (3): the server lost its cache, and the read that follows the miss fails:
/// what was posted there is owed again all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_since_miss_counts_although_the_next_read_fails() {
    let _one = SERIAL.lock().await;
    let mut stub = Stub::start(&[]);
    let front = Front::of(&stub);
    let on = carrier_on(&front.url(), CarrierMode::FiveA, vec![]);
    let short = Duration::from_millis(500);
    let w = world_of(&stub, on, |o| o.retry_5a = (short, short)).await;
    let post_ab = |r: &Req| r.is_post(&w.t_ab);
    // a drain position of A's: the far hub's ack of a first message
    send(&w.ma, &w.mb, "one").await;
    until(30, "posted", || async {
        (count(&stub.requests(), post_ab) == 1).then_some(())
    })
    .await;
    w.b.rt().check();
    w.b.idle().await;
    w.a.rt().check();
    until(30, "one committed", || async {
        (w.a.forward_rows().await == 0).then_some(())
    })
    .await;
    w.a.idle().await;
    let posted = count(&stub.requests(), post_ab);
    send(&w.ma, &w.mb, "two").await;
    until(30, "two posted", || async {
        (count(&stub.requests(), post_ab) == posted + 1).then_some(())
    })
    .await;
    w.a.idle().await;
    let fabric = w.a.fabric.fabric().unwrap();
    assert_eq!(fabric.forward_owed(w.b.id).await.unwrap(), 0, "all posted");
    stub.restart();
    let n = stub.requests().len();
    *front.own.lock().unwrap() = Some(("since=all", UNAVAILABLE));
    w.a.rt().check();
    until(30, "the failed read after the miss", || async {
        (!front.answered("since=all").is_empty()).then_some(())
    })
    .await;
    front.passes();
    until(15, "posted again on the wake", || async {
        (count(&stub.requests()[n..], post_ab) == 1).then_some(())
    })
    .await;
}

/// Lab S3, findings 3 and 4: what a metered cap holds back is in the badge while it waits, and
/// goes when the cap is lifted, with no event and no press.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lifted_cap_posts_what_it_held_and_the_badge_counts_it() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let w = world_with(&stub, CarrierMode::FiveA, ssid_cap(100), |_| {}).await;
    row_of(&w.a);
    assert!(w.a.rt().check());
    w.a.idle().await;
    assert!(w.a.rt().metered_cap_reached());
    send(&w.ma, &w.mb, "held back").await;
    until(30, "the row", || async {
        (w.a.forward_rows().await == 1).then_some(())
    })
    .await;
    w.a.idle().await;
    let badge = || {
        let (s, v) = w.a.http("GET", "relay", "");
        assert_eq!(s, 200);
        assert_eq!(v["paired_hubs"][0]["pending"], 1, "{v}");
        (
            v["gateway"]["pending"].clone(),
            v["gateway"]["state"].clone(),
        )
    };
    let waits = (Value::from(1), Value::from("carrier_pending"));
    assert_eq!(badge(), waits);
    // a settings write or a start gives the row new facts: the count is the pairs' own
    row_of(&w.a);
    assert_eq!(badge(), waits);
    assert_eq!(gateway::facts().pending, 1);
    assert_eq!(count(&stub.requests(), |r| r.is_post(&w.t_ab)), 0);
    let mut s = w.a.settings();
    s.set_metered(ssid_cap(100_000_000)).unwrap();
    let c = consent::carrier_enable_for(&s).unwrap();
    s.set_consent_hash(ConsentKind::CarrierEnable, Some(&c.hash))
        .unwrap();
    w.a.write(&s);
    until(10, "posted", || async {
        (count(&stub.requests(), |r| r.is_post(&w.t_ab)) == 1).then_some(())
    })
    .await;
    assert_eq!(w.a.rt().stats().builds, 1, "the same carrier");
}

/// Lab S3, finding 6: a person reads the two topic names the server's access list grants; the
/// agent's bearer and the `relay` frame every reader shares hold null.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_reads_the_pairs_topics_and_the_agent_reads_null() {
    let _one = SERIAL.lock().await;
    let stub = Stub::start(&[]);
    let w = world(&stub, CarrierMode::FiveA).await;
    let token = DaemonToken::mint().unwrap();
    w.a.api.insert_ext(token.clone());
    let read = |header: &str| {
        let (s, v) = w.a.http_as("GET", "relay", "", header);
        assert_eq!(s, 200, "{v}");
        v["paired_hubs"][0].get("topics").cloned()
    };
    assert_eq!(
        read(""),
        Some(serde_json::json!({ "out": w.t_ab, "in": w.t_ba }))
    );
    let bearer = format!("Authorization: Bearer {}\r\n", token.as_str());
    assert_eq!(read(&bearer), Some(Value::Null));
    let frame = relay7::status(&w.a.api).await.to_string();
    assert!(
        !frame.contains(&w.t_ab) && !frame.contains(&w.t_ba),
        "{frame}"
    );
    // no carrier, no topic
    let mut off = w.a.settings();
    off.set_gateway_enabled(false);
    w.a.write(&off);
    assert_eq!(read(""), Some(Value::Null));
}
