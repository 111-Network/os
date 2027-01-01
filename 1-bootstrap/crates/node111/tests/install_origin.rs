//! Layer 8 row L9 (`os/8-storage/README.md` §11.3; §18.2 G18, the install half): where the installer
//! gets a pinned payload.
//!
//! - a member with no internet route installs a component from its home hub: the real dashboard app
//!   serving the origin, in process, asked at `http://<hub host>:11180/origin/v1/blob/<sha256>`;
//! - whatever else a hub answers (a 404, a wrong size, a wrong hash, an error, a redirect, a cut
//!   body, none at all) falls through to the pinned upstream URL, one request per pin and origin;
//! - a hub that is away costs the limit of a connect, one that takes the request and never answers its
//!   bound, and either once, not once per pin;
//! - no home hub in `fabric/settings`: the upstream alone;
//! - the notice printed before a download names the origins it will ask, and the receipt, once the
//!   bytes are here, the one they came from and which bytes they were: one record per program, whatever
//!   was tried before, on disk before the next download starts;
//! - `fabric/settings` is node111's and the installer is root: what it reads there is the address the
//!   daemon would dial, or nothing.
//!
//! The hub's address is a TEST-NET one, so nothing here can reach a real host: the fetcher of the
//! tests ([`Net`]) sends the production request ([`PayloadFetcher::fetch_hub`]) to a loopback socket
//! instead and logs what the installer asked for.

use node111::daemon::components::manifest::{self, Component};
use node111::daemon::dashboard::{routes, serve_listener, ApiConfig, ApiState, DashboardState};
use node111::daemon::fabric::{self, settings, FabricConfig};
use node111::daemon::origin::{Origin, MANIFEST_NAME, SIGNATURE_NAME};
use node111::daemon::relay::settings::{ConsentKind, RelaySettings};
use node111::daemon::updater::fetch::TARGET_TRIPLE;
use node111::daemon::DaemonLayout;
use node111::install::context::InstallContext;
use node111::install::fetch_components_with;
use node111::install::packages::{home_hub_origin, hub_bound, PayloadFetcher};
use node111::install::receipt::{PayloadSource, Receipt};
use node111::testkit::{MapEnv, MockRunner};
use node111::util::hash::sha256_bytes;
use node111::util::http::{Fetcher, UrlRefused};
use node111::util::run::Output;
use std::ffi::CString;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const HUB: &str = "http://192.0.2.7:11180/origin/v1/";
const HUB_NAME: &str = "your home hub (http://192.0.2.7:11180/origin/v1/)";
const PAYLOAD: &[u8] = b"\x7fELF the pinned bytes of a component";

// ---------------------------------------------------------------- the member

/// A component whose payload is `bytes`, never pre-downloaded.
fn component(id: &str, bytes: &[u8]) -> Component {
    let toml = format!(
        r#"id = "{id}"
adapter = "app:{id}"
title = "Demo {id}"
[install]
prefetch = false
[payload]
kind = "binary"
url = "{}"
sha256 = "{}"
size = {}
[run]
program = "{id}-bin"
health = "none"
[license]
spdx = "MPL-2.0"
read_at = "https://example.invalid/LICENSE"
notice = "Demo {id} (MPL-2.0). You install it."
"#,
        upstream(id),
        sha256_bytes(bytes),
        bytes.len()
    );
    let mut all = manifest::load(&[(format!("{id}.toml"), toml.into_bytes())]);
    all.pop().expect("the declaration registers")
}

fn upstream(id: &str) -> String {
    format!("https://example.invalid/dl/{id}-bin")
}

fn blob(bytes: &[u8]) -> String {
    format!("{HUB}blob/{}", sha256_bytes(bytes))
}

struct Member {
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Member {
    fn new() -> Member {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("111");
        std::fs::create_dir_all(&root).unwrap();
        let receipt = Receipt::new("2026.10.23");
        receipt.write(&root.join("receipt.json")).unwrap();
        Member { root, _dir: dir }
    }

    /// A member enrolled at the test hub, its settings written as the daemon writes them.
    fn enrolled() -> Member {
        let m = Member::new();
        m.settings(&with_address(r#""192.0.2.7:11190""#));
        m
    }

    fn settings(&self, text: &str) {
        std::fs::create_dir_all(self.root.join("fabric")).unwrap();
        std::fs::write(self.root.join("fabric/settings"), text).unwrap();
    }

    /// `111 install --components` for `components`: what the caller was told, with all that was
    /// printed and asked for, in order.
    fn install(&self, components: &[Component], net: &Net) -> (Result<(), String>, Vec<String>) {
        let runner = MockRunner::new(Vec::<(String, Output)>::new());
        let env = MapEnv::new();
        let ctx = InstallContext {
            layout: DaemonLayout {
                root: self.root.clone(),
                etc: self.root.join("etc"),
            },
            fs_root: self.root.clone(),
            runner: &runner,
            env: &env,
            allow_degraded: false,
            min_installer_version: "2026.10.01".parse().unwrap(),
            manifest_base: String::new(),
            manifest_fallback: None,
            health_base: String::new(),
            probe_204: Vec::new(),
            node_ids: || None,
            check_root: false,
        };
        let ids: Vec<String> = components.iter().map(|c| c.id.clone()).collect();
        let done = fetch_components_with(&ctx, net, components, &ids, &mut net.log.clone());
        let done = done.map(|_| ()).map_err(|e| format!("{e:#}"));
        (done, net.log.take())
    }

    fn cached(&self, id: &str) -> Option<Vec<u8>> {
        std::fs::read(self.root.join(format!("cache/packages/{id}/{id}-bin"))).ok()
    }

    /// The receipt's notices as they stand on disk: each program and the source it names.
    fn receipt(&self) -> Vec<(String, Option<String>)> {
        let read = Receipt::read(&self.root.join("receipt.json"));
        let notices = read.unwrap().unwrap().notices;
        let named = |s: PayloadSource| s.origin;
        notices
            .into_iter()
            .map(|n| (n.program, n.source.map(named)))
            .collect()
    }
}

/// What [`Member::receipt`] holds of the component `id`.
fn record(id: &str, source: Option<&str>) -> (String, Option<String>) {
    (format!("Demo {id}"), source.map(str::to_string))
}

/// A settings file whose home hub has `address` (JSON).
fn with_address(address: &str) -> String {
    let node_id = "5a".repeat(32);
    format!(
        r#"{{"schema":1,"hub_role":false,"listen_lan":true,"custody_opt_in":false,
"home_hub":{{"node_id":"{node_id}","address":{address}}},"peers":[]}}"#
    )
}

// ---------------------------------------------------------------- the network

/// What was printed, and what was asked of whom, in order; then the line being printed.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<(Vec<String>, String)>>);

impl Log {
    fn push(&self, line: String) {
        self.0.lock().unwrap().0.push(line);
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap().0)
    }
}

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let (lines, begun) = &mut *self.0.lock().unwrap();
        for part in String::from_utf8_lossy(buf).split_inclusive('\n') {
            begun.push_str(part);
            if let Some(line) = begun.strip_suffix('\n') {
                lines.push(format!("print {line}"));
                begun.clear();
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The member's network: `upstream` is every internet URL that answers, `hub` the socket the home
/// hub's address leads to, and the run ends where it stands at the request for `cut`.
struct Net {
    log: Log,
    hub: Option<SocketAddr>,
    upstream: Vec<(String, Vec<u8>)>,
    cut: Option<String>,
}

impl Net {
    fn new(hub: Option<SocketAddr>, upstream: &[(&str, &[u8])]) -> Net {
        let files = upstream.iter();
        Net {
            log: Log::default(),
            hub,
            upstream: files
                .map(|(id, b)| (self::upstream(id), b.to_vec()))
                .collect(),
            cut: None,
        }
    }

    fn ask(&self, url: &str) {
        self.log.push(format!("ask {url}"));
        if self.cut.as_deref() == Some(url) {
            resume_unwind(Box::new("cut short"));
        }
    }
}

impl PayloadFetcher for Net {
    fn fetch(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        self.ask(url);
        let held = self.upstream.iter().find(|(u, _)| u == url);
        held.map(|(_, b)| b.clone())
            .ok_or_else(|| anyhow::anyhow!("no route to {url}"))
    }

    fn fetch_hub(&self, url: &str, size: u64) -> anyhow::Result<Vec<u8>> {
        self.ask(url);
        let path = url
            .strip_prefix("http://192.0.2.7:11180/")
            .expect("the hub's own address and the origin's port");
        let at = self.hub.expect("a hub is asked only where there is one");
        Fetcher::new(Duration::from_secs(1), 1)?.fetch_hub(&format!("http://{at}/{path}"), size)
    }
}

/// A hub that answers every request with `answer`, then closes; it keeps count.
fn hub_that_sends(answer: Vec<u8>) -> (SocketAddr, Arc<Mutex<usize>>) {
    hub_with(move |conn| {
        let _ = conn.write_all(&answer);
    })
}

fn hub_with(
    answer: impl Fn(&mut TcpStream) + Send + Sync + 'static,
) -> (SocketAddr, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let at = listener.local_addr().unwrap();
    let asked = Arc::new(Mutex::new(0));
    let (count, answer) = (Arc::clone(&asked), Arc::new(answer));
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let (count, answer) = (Arc::clone(&count), Arc::clone(&answer));
            std::thread::spawn(move || {
                let (mut conn, mut head, mut byte) = (conn.unwrap(), Vec::new(), [0u8]);
                while !head.ends_with(b"\r\n\r\n") {
                    // a connection that asks nothing is not a request
                    if conn.read(&mut byte).unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                assert!(head.starts_with(b"GET /origin/v1/blob/"));
                *count.lock().unwrap() += 1;
                answer(&mut conn);
            });
        }
    });
    (at, asked)
}

/// A hub that answers no connect at all, as one behind a closed firewall: a listener whose queue is
/// full, for as long as what fills it is held.
fn hub_that_drops_packets() -> (SocketAddr, TcpListener, Vec<TcpStream>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    // SAFETY: listen(2) on an open socket that listens changes the length of its queue.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    let at = listener.local_addr().unwrap();
    let mut queued = Vec::new();
    while let Ok(conn) = TcpStream::connect_timeout(&at, Duration::from_millis(300)) {
        queued.push(conn);
        assert!(queued.len() < 64, "the queue takes no end");
    }
    (at, listener, queued)
}

fn http(status: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

/// The lines of `log` that start with `what`.
fn of<'a>(log: &'a [String], what: &str) -> Vec<&'a str> {
    log.iter().filter_map(|l| l.strip_prefix(what)).collect()
}

// ---------------------------------------------------------------- the hub is the source

/// The dashboard app of a hub that serves the origin, holding the `l7-D7` fixture release.
async fn real_hub(dir: &Path, payload: &Path) -> SocketAddr {
    let layout = DaemonLayout {
        root: dir.to_path_buf(),
        etc: dir.join("etc"),
    };
    std::fs::create_dir_all(layout.state_dir()).unwrap();
    let mut cfg = ApiConfig::new(layout.clone(), true);
    cfg.persist_auth = false;
    let state = Arc::new(RwLock::new(DashboardState::new("2026.10.14")));
    let api = ApiState::new(state, cfg);
    let hub = fabric::start(FabricConfig::production(&layout, Some("Hub4")), None, &api).await;
    let mut relay = RelaySettings::default();
    relay.set_origin_serve(true);
    let hash = node111::daemon::relay::consent::origin_serve().hash;
    let consent = relay.set_consent_hash(ConsentKind::OriginServe, Some(&hash));
    consent.unwrap();
    hub.set_relay_settings(&relay).await.unwrap();
    api.insert_ext(hub);
    let release = fixture("2026.10.12");
    let manifest = std::fs::read(release.join(MANIFEST_NAME)).unwrap();
    let signature = std::fs::read_to_string(release.join(SIGNATURE_NAME)).unwrap();
    let origin = Origin::shared(&api);
    origin.admit(&manifest, &signature, &[payload]).unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await;
    let listener = listener.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(serve_listener(listener, routes::app(api)));
    at
}

fn fixture(name: &str) -> PathBuf {
    let dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(format!("{dir}/tests/fixtures/l7-D7/{name}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_with_no_internet_route_installs_from_its_hub() {
    let arch = TARGET_TRIPLE.split('-').next().unwrap();
    let payload = fixture(&format!("payload/2026.10.12-{arch}.bin"));
    let hub_dir = tempfile::tempdir().unwrap();
    let hub = real_hub(hub_dir.path(), &payload).await;
    let bytes = std::fs::read(&payload).unwrap();
    let (demo, member) = (component("demo", &bytes), Member::enrolled());
    let net = Net::new(Some(hub), &[]);

    let (done, log) = member.install(std::slice::from_ref(&demo), &net);
    assert_eq!(done, Ok(()));
    assert_eq!(member.cached("demo"), Some(bytes.clone()));
    // one request, to the hub's origin; none left for the internet
    assert_eq!(of(&log, "ask "), [blob(&bytes)]);
    // the notice comes first and says where from; what follows says where it did come from
    assert_eq!(log.len(), 3, "{log:?}");
    let both = format!("comes from {HUB_NAME}, or else {}", upstream("demo"));
    assert!(log[0].starts_with("print 111 install: notice: Demo demo (MPL-2.0;"));
    assert!(log[0].ends_with(&both), "{log:?}");
    let after = format!("print 111 install: Demo demo: downloaded from {HUB_NAME}");
    assert_eq!(log[2], after);
    // the receipt on disk names the source, and the notice's hash is the one enable asks for
    assert_eq!(member.receipt(), [record("demo", Some(HUB_NAME))]);
    let receipt = Receipt::read(&member.root.join("receipt.json")).unwrap();
    let notice = &receipt.unwrap().notices[0];
    assert_eq!(notice.hash, demo.notice_hash());
    assert_eq!(notice.source.as_ref().unwrap().sha256, sha256_bytes(&bytes));
    // nothing is installed: that waits for a human, and stays offline
    assert!(!member.root.join("components").exists());

    // a cached payload is not asked for again, and its source stays on record
    let (done, log) = member.install(&[demo], &net);
    assert_eq!((done, log), (Ok(()), vec![]));
    assert_eq!(member.receipt(), [record("demo", Some(HUB_NAME))]);
}

// ---------------------------------------------------------------- the hub is passed over

#[test]
fn what_the_hub_does_not_serve_comes_from_the_upstream() {
    let mut flipped = PAYLOAD.to_vec();
    flipped[7] ^= 1;
    let longer = [PAYLOAD, b"!"].concat();
    let whole = http("200 OK", PAYLOAD);
    let elsewhere = hub_that_sends(whole.clone()).0;
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{elsewhere}/origin/v1/blob/x\r\nContent-Length: 0\r\n\r\n"
    );
    let sends = |body: &[u8]| http("200 OK", body);
    // (what the hub is said to have done, what it sends, whether it is asked for the next pin)
    let cases = [
        ("status: 404", http("404 Not Found", b"no"), true),
        ("status: 503", http("503 Service Unavailable", b""), true),
        ("sha256 does not match", sends(&flipped), true),
        ("35 bytes, the pin says 36", sends(&PAYLOAD[1..]), true),
        ("larger than request limit", sends(&longer), true),
        ("refusing to follow", redirect.into_bytes(), true),
        ("reading body", whole[..whole.len() - 5].to_vec(), false),
        ("protocol", b"hello\r\n\r\n".to_vec(), false),
    ];
    for (case, answer, asked_again) in cases {
        let (hub, count) = hub_that_sends(answer);
        let net = Net::new(Some(hub), &[("one", PAYLOAD), ("two", PAYLOAD)]);
        let member = Member::enrolled();
        let demos = [component("one", PAYLOAD), component("two", PAYLOAD)];
        let (done, log) = member.install(&demos, &net);
        assert_eq!(done, Ok(()), "{case}");
        let mut asks = vec![blob(PAYLOAD), upstream("one")];
        asks.extend(asked_again.then(|| blob(PAYLOAD)));
        asks.push(upstream("two"));
        assert_eq!(of(&log, "ask "), asks, "{case}: once per pin and origin");
        assert_eq!(
            *count.lock().unwrap(),
            asks.len() - 2,
            "{case}: on the wire"
        );
        assert_eq!(member.receipt().len(), 2, "{case}");
        for id in ["one", "two"] {
            assert_eq!(member.cached(id).as_deref(), Some(PAYLOAD), "{case}");
            let from = record(id, Some(&upstream(id)));
            assert!(member.receipt().contains(&from), "{case}");
            let after = format!(
                "print 111 install: Demo {id}: downloaded from {} (",
                upstream(id)
            );
            assert!(log.iter().any(|l| l.starts_with(&after)), "{case}: {log:?}");
        }
        let said = log.iter().find(|l| l.contains("did not serve it: "));
        assert!(said.is_some_and(|l| l.contains(case)), "{case}: {said:?}");
    }
}

#[test]
fn a_hub_that_is_away_or_stalls_costs_its_bound_once() {
    let demos = [component("one", PAYLOAD), component("two", PAYLOAD)];
    let upstreams = [("one", PAYLOAD), ("two", PAYLOAD)];
    // nobody there: the connection is refused
    let away = SocketAddr::from(([127, 0, 0, 1], 1));
    let drops = hub_that_drops_packets();
    // takes the request, sends all but the last byte, then nothing
    let (stalls, count) = hub_with(|conn| {
        let answer = http("200 OK", PAYLOAD);
        let _ = conn.write_all(&answer[..answer.len() - 1]);
        let _ = conn.read(&mut [0]);
    });
    let bound = hub_bound(PAYLOAD.len() as u64);
    let cases = [
        (away, bound / 2),
        (drops.0, bound / 2),
        (stalls, bound + bound / 2),
    ];
    for (hub, most) in cases {
        let (member, net) = (Member::enrolled(), Net::new(Some(hub), &upstreams));
        let began = Instant::now();
        let (done, log) = member.install(&demos, &net);
        assert_eq!(done, Ok(()));
        assert!(began.elapsed() < most, "{:?}", began.elapsed());
        let asks = [blob(PAYLOAD), upstream("one"), upstream("two")];
        assert_eq!(of(&log, "ask "), asks);
        assert!(
            log.last().unwrap().contains("gave no answer before"),
            "{log:?}"
        );
        assert_eq!(member.cached("two").as_deref(), Some(PAYLOAD));
    }
    assert_eq!(*count.lock().unwrap(), 1);
}

/// The hub's LAN address is plain http to a host that is not loopback, which passes the fetcher only
/// as the typed exception (Layer 7 §9.5 T6). `0.0.0.0` is such a host to it, and leads to the hub
/// here.
#[test]
fn the_hub_is_asked_under_the_typed_exception() {
    let (hub, _) = hub_that_sends(http("200 OK", PAYLOAD));
    let url = format!("http://0.0.0.0:{}/origin/v1/blob/x", hub.port());
    let fetcher = Fetcher::new(Duration::from_secs(1), 1).unwrap();
    let size = PAYLOAD.len() as u64;
    assert_eq!(fetcher.fetch_hub(&url, size).unwrap(), PAYLOAD);
    // the same URL is no upstream
    let err = fetcher.fetch(&url).unwrap_err();
    assert!(err.downcast_ref::<UrlRefused>().is_some(), "{err:#}");
}

/// A proxy the environment names is the way to the internet, not to a hub on the LAN. The environment
/// is the whole process's, so the test runs itself again in one that names a proxy nobody runs.
#[test]
fn a_proxy_in_the_environment_does_not_come_between_a_member_and_its_hub() {
    const NAME: &str = "a_proxy_in_the_environment_does_not_come_between_a_member_and_its_hub";
    if std::env::var_os("NODE111_TEST_PROXY").is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env("NODE111_TEST_PROXY", "1")
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        return assert!(out.status.success() && said.contains("1 passed"), "{said}");
    }
    let (hub, _) = hub_that_sends(http("200 OK", PAYLOAD));
    let url = format!("http://{hub}/origin/v1/blob/x");
    let fetcher = Fetcher::new(Duration::from_secs(5), 1 << 20).unwrap();
    assert!(
        fetcher.fetch(&url).is_err(),
        "the environment names the proxy"
    );
    let bytes = fetcher.fetch_hub(&url, PAYLOAD.len() as u64);
    assert_eq!(bytes.unwrap(), PAYLOAD);
}

#[test]
fn the_bound_grows_with_the_payload_and_stays_a_bound() {
    assert_eq!(hub_bound(1), Duration::from_secs(10));
    // the Delta Chat core and the largest payload a declaration can pin
    assert_eq!(hub_bound(26_811_824), Duration::from_secs(61));
    assert_eq!(hub_bound(512 << 20), Duration::from_secs(1034));
}

#[test]
fn a_payload_no_origin_serves_is_an_error_that_names_both() {
    let (hub, _) = hub_that_sends(http("404 Not Found", b""));
    let (member, net) = (Member::enrolled(), Net::new(Some(hub), &[]));
    let (done, _) = member.install(&[component("demo", PAYLOAD)], &net);
    let err = done.unwrap_err();
    assert!(err.contains("404") && err.contains("no route to"), "{err}");
    assert_eq!(member.cached("demo"), None);
    // the notice was shown and stays recorded; nothing came, so it names no source
    assert_eq!(member.receipt(), [record("demo", None)]);
}

/// A receipt names a source only for bytes that came from it: a download that failed leaves none, and
/// whatever was tried before, a program has the one record.
#[test]
fn the_receipt_names_the_source_of_the_bytes_and_no_other() {
    let member = Member::new();
    let demo = component("demo", PAYLOAD);
    let install = |net: &Net, demo: &Component| member.install(std::slice::from_ref(demo), net);
    let (serves, _) = hub_that_sends(http("200 OK", PAYLOAD));
    let (holds_nothing, _) = hub_that_sends(http("404 Not Found", b""));

    // no hub yet and no internet route: nothing came from the upstream it asked
    let (done, _) = install(&Net::new(None, &[]), &demo);
    assert!(done.is_err());
    assert_eq!(member.receipt(), [record("demo", None)]);

    // enrolled by now: the notice is shown again, for it names other origins, and the source is the hub
    member.settings(&with_address(r#""192.0.2.7:11190""#));
    for _ in 0..2 {
        let (done, log) = install(&Net::new(Some(serves), &[]), &demo);
        assert_eq!(done, Ok(()));
        assert!(log[0].starts_with("print 111 install: notice: Demo demo"));
        assert_eq!(member.receipt(), [record("demo", Some(HUB_NAME))]);
        // with the cache gone the same download is made, and recorded, again
        std::fs::remove_dir_all(member.root.join("cache")).unwrap();
    }

    // gone from the hub as well: what came once is no source of what is not here
    let (done, _) = install(&Net::new(Some(holds_nothing), &[]), &demo);
    assert!(done.is_err());
    assert_eq!(member.receipt(), [record("demo", None)]);

    // a release with another pin and another notice: its record takes the place of the former
    let newer = [PAYLOAD, b", newer"].concat();
    let mut next = component("demo", &newer);
    next.license.notice.push_str(" It is newer.");
    let net = Net::new(Some(holds_nothing), &[("demo", &newer)]);
    assert_eq!(install(&net, &next).0, Ok(()));
    assert_eq!(member.receipt(), [record("demo", Some(&upstream("demo")))]);
    let receipt = Receipt::read(&member.root.join("receipt.json")).unwrap();
    assert_eq!(receipt.unwrap().notices[0].hash, next.notice_hash());
}

/// Ctrl-C or a power loss during a download costs that download alone: the notices were on disk
/// before the first, and what had landed keeps its source, which no later run could tell.
#[test]
fn a_run_cut_short_keeps_the_notices_and_the_source_of_what_landed() {
    let (hub, _) = hub_that_sends(http("200 OK", PAYLOAD));
    let member = Member::enrolled();
    let demos = [
        component("gone", b"nobody has it"),
        component("one", PAYLOAD),
        component("two", b"the larger one"),
    ];
    let cut_at = |url: String| {
        let mut net = Net::new(Some(hub), &[]);
        net.cut = Some(url);
        let run = catch_unwind(AssertUnwindSafe(|| member.install(&demos, &net)));
        assert!(run.is_err(), "the run is cut short");
        let receipt = Receipt::read(&member.root.join("receipt.json")).unwrap();
        // a payload that did not come is the command's error, and no lasting defect of the install
        assert_eq!(receipt.unwrap().degrade_branches, Vec::<String>::new());
    };

    cut_at(blob(b"nobody has it"));
    let none = ["gone", "one", "two"].map(|id| record(id, None));
    assert_eq!(member.receipt(), none);

    cut_at(upstream("two"));
    assert_eq!(member.cached("one").as_deref(), Some(PAYLOAD));
    let of_one = record("one", Some(HUB_NAME));
    assert!(member.receipt().contains(&of_one), "{:?}", member.receipt());

    // the same command again: what is here is not asked for, and is still said to be the hub's
    let net = Net::new(Some(hub), &[("two", b"the larger one")]);
    let (_, log) = member.install(&demos, &net);
    assert!(!log.contains(&format!("ask {}", blob(PAYLOAD))), "{log:?}");
    assert!(member.receipt().contains(&of_one));
    let of_two = record("two", Some(&upstream("two")));
    assert!(member.receipt().contains(&of_two));
}

/// A source is that of the bytes it was written for: a later pin under the same notice, its file put
/// in the cache by hand, is not said to come from there.
#[test]
fn a_source_does_not_pass_to_another_payload() {
    let member = Member::enrolled();
    let (hub, _) = hub_that_sends(http("200 OK", PAYLOAD));
    let net = Net::new(Some(hub), &[]);
    let (demo, newer) = (component("demo", PAYLOAD), [PAYLOAD, b", newer"].concat());
    assert_eq!(member.install(&[demo], &net).0, Ok(()));
    assert_eq!(member.receipt(), [record("demo", Some(HUB_NAME))]);

    let next = component("demo", &newer);
    std::fs::write(member.root.join("cache/packages/demo/demo-bin"), &newer).unwrap();
    let (done, log) = member.install(&[next], &net);
    assert_eq!((done, of(&log, "ask ")), (Ok(()), vec![]));
    assert_eq!(member.receipt(), [record("demo", None)]);
}

// ---------------------------------------------------------------- no hub

#[test]
fn without_a_home_hub_the_upstream_alone_is_asked() {
    let none = r#"{"schema":1,"hub_role":true,"listen_lan":true,"custody_opt_in":false,"home_hub":null,"peers":[]}"#;
    for settings in [None, Some(none.to_string()), Some(with_address("null"))] {
        let member = Member::new();
        if let Some(text) = &settings {
            member.settings(text);
        }
        let net = Net::new(None, &[("demo", PAYLOAD)]);
        let (done, log) = member.install(&[component("demo", PAYLOAD)], &net);
        assert_eq!(done, Ok(()));
        // the one notice line, naming the one source, then the one request
        assert_eq!(log.len(), 2, "{log:?}");
        let source = format!("comes from {}", upstream("demo"));
        assert!(log[0].starts_with("print 111 install: notice: Demo demo"));
        assert!(log[0].ends_with(&source), "{log:?}");
        assert_eq!(log[1], format!("ask {}", upstream("demo")));
        assert_eq!(member.receipt(), [record("demo", Some(&upstream("demo")))]);
    }
}

// ---------------------------------------------------------------- what node111 can write

#[test]
fn only_an_address_a_hub_can_have_is_taken_from_the_settings() {
    let member = Member::new();
    let origin = |address: &str| {
        member.settings(&with_address(&serde_json::to_string(address).unwrap()));
        home_hub_origin(&member.root)
    };
    // the fabric's port is dropped: the origin is on the dashboard's
    for (address, base) in [
        ("192.0.2.7:11190", HUB),
        ("192.0.2.7:80", HUB),
        ("[fd00::7]:11190", "http://[fd00::7]:11180/origin/v1/"),
    ] {
        assert_eq!(origin(address).unwrap().as_deref(), Some(base));
    }
    for address in [
        "",
        "192.0.2.7",
        "192.0.2.7:0",
        "192.0.2.7:99999",
        "192.0.2.7:11190 ",
        "192.0.2.7:11190\n",
        "192.0.2.7:11190/../x",
        "192.0.2.7:11190:80",
        "http://192.0.2.7:11190",
        "user@192.0.2.7:11190",
        "hub.example:11190",
        "hub.example/x:80",
        "0.0.0.0:11190",
        "127.0.0.1:11190",
        "[::1]:11190",
        "[::ffff:127.0.0.1]:11190",
        "224.0.0.1:11190",
        "255.255.255.255:11190",
    ] {
        let err = format!("{:#}", origin(address).unwrap_err());
        assert_eq!(
            err, "fabric/settings is not a file the daemon would take",
            "{address:?}"
        );
    }
}

/// The installer's home hub is the daemon's: from a file the daemon refuses, whole and for whatever
/// row, neither takes one.
#[test]
fn the_installer_and_the_daemon_take_the_same_hub() {
    let good = with_address(r#""192.0.2.7:11190""#);
    let (id, other) = ("5a".repeat(32), "6b".repeat(32));
    let with = |key: &str, rows: &str| {
        let tail = format!(r#""{key}":[{rows}]}}"#);
        good.replace(r#""peers":[]}"#, &tail)
    };
    let pair = format!(r#"{{"node_id":"{other}","role":"peer","via":"tcp"}}"#);
    let cases = [
        ("as the daemon writes it", good.clone(), true),
        ("and a pair", with("paired_hubs", &pair), true),
        (
            "an address alone",
            r#"{"schema":1,"home_hub":{"address":"192.0.2.7:11190"}}"#.to_string(),
            false,
        ),
        ("no NodeId", good.replace(&id, "hub"), false),
        (
            "its NodeId in capitals",
            good.replace(&id, &id.to_uppercase()),
            false,
        ),
        (
            "a peer with no address",
            with(
                "peers",
                &format!(r#"{{"node_id":"{other}","address":"x"}}"#),
            ),
            false,
        ),
        (
            "a pair with the home hub",
            with("paired_hubs", &pair.replace(&other, &id)),
            false,
        ),
    ];
    for (case, text, taken) in cases {
        let member = Member::new();
        member.settings(&text);
        let asked = home_hub_origin(&member.root);
        // the daemon's own reading comes second: it moves a file it refuses aside
        let loaded = settings::load(&member.root.join("fabric"), false, true);
        let dialled = loaded.persisted.fabric.home_hub.and_then(|h| h.address);
        assert_eq!(dialled.is_some(), taken, "{case}");
        assert_eq!(asked.ok(), taken.then(|| Some(HUB.to_string())), "{case}");
    }
}

/// The file is read through its directory's descriptor, a path in `/proc`. Where none is mounted (a
/// bare chroot) the hub is passed over with a word, not as if the node had none.
#[test]
fn a_settings_file_out_of_reach_is_not_a_missing_one() {
    let member = Member::enrolled();
    let root = CString::new(member.root.to_str().unwrap()).unwrap();
    let read = std::thread::spawn(move || {
        // SAFETY: unshare(2) gives this thread alone a root directory of its own, which chroot(2)
        // changes to a NUL-terminated path.
        let moved = unsafe { libc::unshare(libc::CLONE_FS) + libc::chroot(root.as_ptr()) } == 0;
        moved.then(|| home_hub_origin(Path::new("/")))
    });
    let Some(read) = read.join().unwrap() else {
        return eprintln!("SKIPPED: no chroot here (it needs root)");
    };
    let err = format!("{:#}", read.unwrap_err());
    assert!(err.contains("/proc"), "{err}");
}

#[test]
fn a_settings_file_that_is_none_names_no_hub_and_stops_nothing() {
    let good = with_address(r#""192.0.2.7:11190""#);
    type Plant<'a> = &'a dyn Fn(&Path);
    let cases: [(&str, Plant); 9] = [
        ("a link to a good file", &|fabric| {
            std::fs::write(fabric.join("other"), &good).unwrap();
            symlink("other", fabric.join("settings")).unwrap();
        }),
        ("a link to a file of root's", &|fabric| {
            symlink("/etc/shadow", fabric.join("settings")).unwrap();
        }),
        ("a FIFO", &|fabric| {
            let path = CString::new(fabric.join("settings").to_str().unwrap());
            // SAFETY: a NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(path.unwrap().as_ptr(), 0o600) }, 0);
        }),
        ("a directory", &|fabric| {
            std::fs::create_dir(fabric.join("settings")).unwrap();
        }),
        ("more than any settings file", &|fabric| {
            let padded = format!("{good}{}", " ".repeat(64 * 1024));
            std::fs::write(fabric.join("settings"), padded).unwrap();
        }),
        ("no JSON", &|fabric| {
            std::fs::write(fabric.join("settings"), "secret \u{1b}[2J").unwrap();
        }),
        ("nesting without end", &|fabric| {
            let deep = format!(r#"{{"schema":1,"home_hub":{}"#, "[".repeat(60_000));
            std::fs::write(fabric.join("settings"), deep).unwrap();
        }),
        ("another schema", &|fabric| {
            let other = good.replace(r#""schema":1"#, r#""schema":2"#);
            std::fs::write(fabric.join("settings"), other).unwrap();
        }),
        ("`fabric` itself a link", &|fabric| {
            let aside = fabric.with_file_name("aside");
            std::fs::rename(fabric, &aside).unwrap();
            std::fs::write(aside.join("settings"), &good).unwrap();
            symlink(&aside, fabric).unwrap();
        }),
    ];
    for (case, plant) in cases {
        let member = Member::new();
        let fabric = member.root.join("fabric");
        std::fs::create_dir(&fabric).unwrap();
        plant(&fabric);
        let err = format!("{:#}", home_hub_origin(&member.root).unwrap_err());
        assert!(err.starts_with("fabric/settings "), "{case}: {err}");
        assert!(!err.contains("secret") && !err.contains('\u{1b}'), "{case}");
        // the install goes on, from the upstream
        let net = Net::new(None, &[("demo", PAYLOAD)]);
        let (done, log) = member.install(&[component("demo", PAYLOAD)], &net);
        assert_eq!(done, Ok(()), "{case}");
        let said = format!("print 111 install: your home hub is not asked: {err}");
        assert_eq!(log[0], said, "{case}");
        assert_eq!(of(&log, "ask "), [upstream("demo")], "{case}");
    }
}
