//! Routes that answer for a write, on a full disk: `500 internal`, never a success that the next
//! restart undoes (Layer 4 §11 sign-out, §6.3 forget; Layer 6 §2.1 rule 5, a component's switch), and
//! what holds of a change made of two files (Layer 4 §10 settings, Layer 6 §12 posture). And the word
//! of a release on probation, which the root helper cannot write down.
//!
//! The full disk is a small `RLIMIT_FSIZE` with `SIGXFSZ` ignored: a write past it fails and every
//! file stays readable, for root too. It holds for the whole process, so this binary has one test.

use node111::daemon::bridge::{Bridge, BridgeConfig};
use node111::daemon::components::manifest;
use node111::daemon::components::{consent, Components, ComponentsConfig, Dependencies, Wiring};
use node111::daemon::dashboard::api_v1::auth::{self, AuthStore};
use node111::daemon::dashboard::api_v1::transport::TransportApi;
use node111::daemon::dashboard::{
    routes, serve_listener, ApiConfig, ApiState, DashboardState, SharedState,
};
use node111::daemon::devices::applier::Applier;
use node111::daemon::devices::store::{Entry, Store, Summary};
use node111::daemon::devices::{self, DeviceKind, DeviceRegistry, RegistryConfig, Transport};
use node111::daemon::fabric::{self, FabricConfig};
use node111::daemon::ports::PortTable;
use node111::daemon::services::ServiceId;
use node111::daemon::supervise::ChildControl;
use node111::daemon::transport::posture::Spine;
use node111::daemon::transport::rnstatus::{FactsCache, Rnstatus, TickConfig};
use node111::daemon::transport::{config, interfaces};
use node111::daemon::{DaemonLayout, Layer6};
use node111::probation::{Awake, Journal, Now, Signal, PROBATION_SECS};
use node111::testkit::MockRunner;
use node111::update_guard;
use node111::update_helper::{self, HelperAction};
use node111::util::hash::sha256_bytes;
use node111::util::run::Output;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, RwLock};

/// A directory deeper than this process has open files to remove it with, where the daemon writes its
/// word: it cannot be removed, but its place is free.
fn a_deep_directory_is_out_of_the_way(state: &std::path::Path) {
    let word = Signal::Confirmed;
    let mut deep = state.join(word.file());
    for _ in 0..400 {
        deep.push("d");
    }
    std::fs::create_dir_all(&deep).unwrap();
    // SAFETY: getrlimit and setrlimit read and write only `old` and `few`.
    unsafe {
        let mut old: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut old), 0);
        let few = libc::rlimit {
            rlim_cur: 100,
            ..old
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &few), 0);
        word.take(state);
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &old), 0);
    }
    assert!(!word.stands(state));
    word.send(state, "2026.12.02", "2026-12-26T00:00:00Z")
        .unwrap();
    let left = std::fs::read_dir(state).unwrap().flatten();
    let gone = left.filter(|e| e.file_name().to_string_lossy().contains(".gone-"));
    assert_eq!(gone.count(), 1, "only the limit kept it from being removed");
}

/// Every write to a file fails until this is dropped.
struct FullDisk(libc::rlimit);

impl FullDisk {
    fn new() -> Self {
        Self::room(0)
    }

    /// As [`Self::new`], for files past `bytes`.
    fn room(bytes: libc::rlim_t) -> Self {
        // SAFETY: getrlimit, signal and setrlimit read and write only `old` and `small`.
        unsafe {
            let mut old: libc::rlimit = std::mem::zeroed();
            assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut old), 0);
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            let small = libc::rlimit {
                rlim_cur: bytes,
                ..old
            };
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &small), 0);
            FullDisk(old)
        }
    }
}

impl Drop for FullDisk {
    fn drop(&mut self) {
        // SAFETY: setrlimit reads only `self.0`.
        unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &self.0) };
    }
}

struct NoDeps;
impl Dependencies for NoDeps {
    fn child(&self, _: ServiceId) -> Option<ChildControl> {
        None
    }
    fn serving(&self, _: ServiceId) -> bool {
        false
    }
}

/// The payload of `demo`, an optional component: ready, then idle until it is stopped.
const DEMO: &[u8] = b"#!/bin/sh\necho '{\"type\":\"ready\"}'\nexec cat\n";

fn demo_toml() -> String {
    format!(
        r#"id = "demo"
adapter = "app:demo"
title = "Demo"
[payload]
kind = "binary"
url = "https://example.invalid/dl/demo-bin"
sha256 = "{}"
size = {}
[run]
program = "demo-bin"
health = "ready"
[license]
spdx = "MPL-2.0"
read_at = "https://example.invalid/LICENSE"
notice = "This installs demo (MPL-2.0). You install it."
"#,
        sha256_bytes(DEMO),
        DEMO.len()
    )
}

/// `method path` with `cookie`: the status, the head and the JSON body.
fn send(port: u16, method: &str, path: &str, cookie: &str) -> (u16, String, Value) {
    send_body(port, method, path, cookie, "{}")
}

/// `PATCH path` with `body`: the status, and the problem's detail or the body.
fn patch(port: u16, path: &str, body: Value) -> (u16, String) {
    let (status, _, got) = send_body(port, "PATCH", path, "", &body.to_string());
    let detail = got["detail"].as_str().map(String::from);
    (status, detail.unwrap_or_else(|| got.to_string()))
}

fn send_body(
    port: u16,
    method: &str,
    path: &str,
    cookie: &str,
    body: &str,
) -> (u16, String, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\
         Content-Type: application/json\r\nCookie: s111={cookie}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (
        status,
        head.to_ascii_lowercase(),
        serde_json::from_str(body).unwrap_or(Value::Null),
    )
}

/// The probation journal cannot be written (security.md S4): the daemon's word that its release is
/// healthy stays where it is, for the guard and for the helper's next pass.
fn a_word_that_was_not_written_down_is_not_lost() {
    const FLIP: u64 = 1_760_000_000;
    let at = |boot: &str, late: u64| Now {
        epoch: FLIP + late,
        awake: Some(Awake {
            boot_id: boot.into(),
            mono_s: late,
        }),
    };
    let dir = tempfile::tempdir().unwrap();
    let layout = DaemonLayout {
        root: dir.path().to_path_buf(),
        etc: dir.path().join("etc"),
    };
    let state = layout.state_dir();
    std::fs::create_dir_all(&state).unwrap();
    for release in ["2026.12.01", "2026.12.02"] {
        std::fs::create_dir_all(layout.root.join("releases").join(release)).unwrap();
    }
    update_helper::flip_current(&layout, "2026.12.02").unwrap();
    let journal = state.join("update.json");
    Journal::begin("2026.12.02", "2026.12.01", &at("a", 0))
        .write(&journal)
        .unwrap();
    Signal::Confirmed
        .send(&state, "2026.12.02", "2026-12-26T00:00:00Z")
        .unwrap();
    let none = MockRunner::new(Vec::<(String, Output)>::new());
    {
        let _full = FullDisk::new();
        update_helper::run_with(&layout, &none, at("a", 70)).unwrap_err();
        assert!(Journal::read(&journal).unwrap().unwrap().open());
        // Nor can a new boot be counted: the wall clock says when it is over, and the word holds.
        for late in [5, PROBATION_SECS + 5] {
            let report = update_guard::run_with(&layout, &none, at("b", late));
            assert_eq!(report.reverted, None, "{late} s");
        }
        let read = Journal::read(&journal).unwrap().unwrap();
        assert_eq!(
            read,
            Journal::begin("2026.12.02", "2026.12.01", &at("a", 0))
        );
    }
    let done = update_helper::run_with(&layout, &none, at("b", 700)).unwrap();
    let version = "2026.12.02".into();
    assert_eq!(done.actions, [HelperAction::Finalized { version }]);
    assert!(!Signal::Confirmed.stands(&state));
    a_deep_directory_is_out_of_the_way(&state);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_route_reports_a_change_that_a_restart_undoes() {
    a_word_that_was_not_written_down_is_not_lost();
    let dir = tempfile::tempdir().unwrap();
    let layout = DaemonLayout {
        root: dir.path().to_path_buf(),
        etc: dir.path().join("etc"),
    };
    let state = layout.state_dir();
    std::fs::create_dir_all(&state).unwrap();
    let dash: SharedState = Arc::new(RwLock::new(DashboardState::new("2026.12.24")));
    let api = ApiState::new(dash, ApiConfig::new(layout.clone(), false));
    let mut cfg = RegistryConfig::production(&layout);
    // nothing plugged in, and nothing of this machine is looked at
    cfg.roots.sys = dir.path().join("sys");
    cfg.roots.dev = dir.path().join("dev");
    // but one board that was, renamed and identified before
    let board = "abcd1234abcd1234";
    let mut entry = Entry::new("2026-12-01T00:00:00Z".into(), "2026-12-02T00:00:00Z".into());
    entry.alias = Some("Roof".into());
    entry.last_record_summary = Some(Summary {
        kind: DeviceKind::Radio,
        name: "Board".into(),
        transport: Transport::UsbSerial,
        capabilities: vec![],
        service_id: None,
        kb_entry: None,
        identity: Default::default(),
        id_basis: "serial".into(),
        matched: None,
        firmware: None,
    });
    let mut store = Store::load(&state.join(devices::store::FILE));
    store.devices.insert(board.into(), entry);
    store.flush(true).unwrap();
    let reg = devices::install(&api, cfg.clone());
    let components = Components::new(
        ComponentsConfig::new(&layout.root),
        manifest::load(&[("demo.toml".to_string(), demo_toml().into_bytes())]),
        Wiring {
            cmd: Arc::new(MockRunner::new(Vec::<(String, Output)>::new())),
            ports: Arc::new(PortTable::new()),
            deps: Arc::new(NoDeps),
            tick: Arc::new(|| 1),
        },
    );
    api.insert_ext(components.clone());
    let down = fabric::start(FabricConfig::production(&layout, None), None, &api).await;
    let bridge = Bridge::new(BridgeConfig::new(&layout.root), down, &api);
    let layer6 = Layer6::new(bridge, components.clone(), None);
    let cache = layout.root.join("cache/packages/demo");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("demo-bin"), DEMO).unwrap();
    let notice = components.get("demo").unwrap().notice_hash();
    components.enable("demo", Some(&notice)).await.unwrap();
    let switch = || consent::load(&layout.root).record("demo").enabled;
    let pair = |ip: &str| {
        let s = api.auth.pair(ip.parse().unwrap(), &api.auth.pair_code());
        s.unwrap().token
    };
    let (out, gone, kept) = (pair("10.0.0.1"), pair("10.0.0.2"), pair("10.0.0.3"));
    reg.tick(&api).await;
    let devices = reg.list().unwrap();
    let gone_id = &devices
        .iter()
        .find(|d| d.identity["ip"] == "10.0.0.2")
        .unwrap()
        .id;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(serve_listener(listener, routes::app(Arc::clone(&api))));
    let on_disk = || std::fs::read_to_string(state.join(auth::SESSIONS_FILE)).unwrap();
    let off = "/api/v1/bridge/components/demo/disable";
    let remove = "/api/v1/bridge/components/demo/remove-files";
    let forget = format!("/api/v1/devices/{gone_id}");

    let full = FullDisk::new();
    // a component stops, so its files (what may fill the disk) can go; the answer says that the
    // switch was not saved
    let (status, _, body) = send(port, "POST", off, "");
    assert_eq!((status, &body["code"]), (500, &"internal".into()), "{body}");
    assert!(components.stdio("demo").await.is_none(), "it runs no more");
    let (status, _, body) = send(port, "POST", remove, "");
    assert_eq!(status, 200, "{body}");
    assert!(!layout.root.join("components/demo").exists());
    layer6.tick_once().await;
    assert!(switch(), "what a restart would start");
    // a sign-out holds in this run, and the answer says that it was not saved and what a restart does
    let (status, head, body) = send(port, "POST", "/api/v1/auth/logout", &out);
    assert_eq!((status, &body["code"]), (500, &"internal".into()), "{body}");
    assert!(head.contains("max-age=0"), "the cookie goes too: {head}");
    let detail = body["detail"].as_str().unwrap();
    assert!(
        detail.contains("every browser has to pair again"),
        "{detail}"
    );
    let (status, _, body) = send(port, "DELETE", &forget, "");
    assert_eq!((status, &body["code"]), (500, &"internal".into()), "{body}");
    for token in [&out, &gone] {
        assert!(api.auth.session_for(token).is_none());
        let hash = sha256_bytes(token.as_bytes());
        assert!(on_disk().contains(&hash), "still in the file");
    }
    // which a restart on the same full disk takes no session from
    let restarted = AuthStore::open(Some(state.clone()));
    for token in [&out, &gone, &kept] {
        assert!(restarted.session_for(token).is_none());
    }
    // and says so for every one, also past what the store remembers to write again
    for i in 0..=auth::MAX_SESSIONS {
        let more = pair(&format!("10.0.1.{i}"));
        for time in ["first", "second"] {
            assert!(api.auth.logout(&more).is_err(), "sign-out {i}, {time} time");
        }
    }
    drop(full);

    // with room again the next ticks save the switch and both sign-outs
    layer6.tick_once().await;
    assert!(!switch());
    reg.tick(&api).await;
    let again = AuthStore::open(Some(state.clone()));
    assert!(again.session_for(&out).is_none() && again.session_for(&gone).is_none());
    assert!(again.session_for(&kept).is_some());
    // and so does the same request again, without that tick
    let full = FullDisk::new();
    let (status, _, _) = send(port, "POST", "/api/v1/auth/logout", &kept);
    assert_eq!(status, 500);
    drop(full);
    let (status, _, _) = send(port, "POST", "/api/v1/auth/logout", &kept);
    assert_eq!(status, 204);
    assert!(!on_disk().contains(&sha256_bytes(kept.as_bytes())));

    // a switch still owed never undoes a later enable, and goes with any write of its file
    let unsaved_off = || {
        let full = FullDisk::new();
        assert_eq!(send(port, "POST", off, "").0, 500);
        drop(full);
        assert!(switch());
    };
    components.enable("demo", None).await.unwrap();
    unsaved_off();
    components.enable("demo", None).await.unwrap();
    layer6.tick_once().await;
    assert!(switch());
    unsaved_off();
    consent::update_file(&layout.root, |_| Ok(())).unwrap();
    assert!(!switch());
    components.enable("demo", None).await.unwrap();
    let (status, _, body) = send(port, "POST", off, "");
    assert_eq!(status, 200, "{body}");
    assert!(!switch());

    // room for the identify consents without the board's id, and for nothing longer: the board
    // stays, its consent is withdrawn, and the answer says so
    assert!(reg.remember_consent(board));
    let forget = format!("/api/v1/devices/{board}");
    let full = FullDisk::room(40);
    let (status, _, body) = send(port, "DELETE", &forget, "");
    drop(full);
    assert_eq!((status, &body["code"]), (500, &"internal".into()), "{body}");
    let detail = body["detail"].as_str().unwrap();
    assert!(detail.contains("asks for your consent again"), "{detail}");
    assert_eq!(reg.get(board).unwrap().alias.as_deref(), Some("Roof"));
    let again = DeviceRegistry::new(cfg);
    assert!(!reg.has_consent(board) && !again.has_consent(board));
    // with nothing written at all nothing changed
    assert!(reg.remember_consent(board));
    let full = FullDisk::new();
    let (status, _, body) = send(port, "DELETE", &forget, "");
    drop(full);
    let detail = body["detail"].as_str().unwrap();
    assert_eq!(
        (status, detail.starts_with("Nothing changed.")),
        (500, true)
    );
    assert!(reg.has_consent(board));

    // two files, the second in the way of its write and no room to put the first back: the answer
    // names what holds
    let path = "/api/v1/settings";
    let file = state.join("settings.json");
    let name = "an attic with a view over the harbour";
    assert_eq!(patch(port, path, json!({ "alias": name })).0, 200);
    let long = std::fs::metadata(&file).unwrap().len();
    std::fs::create_dir_all(state.join("offer.json/full")).unwrap();
    let full = FullDisk::room(long - 1);
    let (status, detail) = patch(port, path, json!({ "alias": null, "offer": "dismissed" }));
    drop(full);
    assert_eq!(status, 500, "{detail}");
    assert!(
        detail.contains("settings.json holds the change"),
        "{detail}"
    );
    assert!(!std::fs::read_to_string(&file).unwrap().contains(name));

    // the transport's own file and the config rendered from it
    let startup = interfaces::startup(
        &state,
        &state.join(devices::store::FILE),
        &config::config_path(&layout),
    );
    let quiet = Arc::new(MockRunner::new(Vec::<(String, Output)>::new()));
    let rnstatus = Arc::new(Rnstatus::new(quiet, &layout.root));
    let spine = Spine::new(layout.clone(), startup, rnstatus, false, None);
    spine.write_config().unwrap();
    api.insert_ext(Arc::new(TransportApi {
        spine: Arc::clone(&spine),
        facts: FactsCache::new(TickConfig::default()),
    }));
    api.insert_ext(Applier::production(&api, Arc::clone(&spine), None, None).unwrap());
    let path = "/api/v1/transport/posture";
    let (callsign, region) = (|| spine.file().radio.callsign, || spine.file().radio.region);
    let toml = interfaces::path(&layout.state_dir());
    let size = || std::fs::metadata(&toml).unwrap().len();
    let on_disk = || std::fs::read_to_string(&toml).unwrap();
    // room for the region, which the applier keeps, and not for the callsign after it
    let (status, body) = patch(port, path, json!({ "region": "EU_868" }));
    assert_eq!(status, 200, "{body}");
    let full = FullDisk::room(size());
    let both = json!({ "region": "US", "callsign": "N0CALL" });
    let (status, detail) = patch(port, path, both);
    drop(full);
    assert_eq!(status, 500, "{detail}");
    assert!(
        detail.contains("radio.region.set US") && detail.contains("not saved"),
        "{detail}"
    );
    assert_eq!((region().as_deref(), callsign()), (Some("US"), None));
    assert!(on_disk().contains("\"US\""));
    // no room to put it back
    let (status, body) = patch(port, path, json!({ "callsign": "N0CALL" }));
    assert_eq!(status, 200, "{body}");
    let cfg = config::config_path(&layout);
    std::fs::remove_file(&cfg).unwrap();
    std::fs::create_dir_all(cfg.join("full")).unwrap();
    let full = FullDisk::room(size() - 1);
    let (status, detail) = patch(port, path, json!({ "callsign": null }));
    drop(full);
    assert_eq!(status, 500, "{detail}");
    assert!(
        detail.contains("interfaces.toml holds the change"),
        "{detail}"
    );
    assert_eq!(callsign(), None, "in memory as on disk");
    assert!(!on_disk().contains("N0CALL"));
}
