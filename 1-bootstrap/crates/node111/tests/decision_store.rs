//! Layer 8 row D7 (`os/8-storage/README.md` §2.4 rule 5; §3 J9; §16.1; §16.2; G13 (12)):
//! proposals and decisions from the node-state store, over the real routes and Layer 6's real
//! applier. The pending record before the action and the result after it, both read through
//! `GET /api/v1/proposals/{id}`; a refused apply reopened; no decision file; a pending decision
//! kept by a reclaim; `503 store_unavailable` with nothing applied; and a writer killed (`kill -9`)
//! after `decision_begin` committed, whose record a store reopened with its key still holds, so a
//! retried accept applies nothing. And row D8's revert: a decision on a proposal whose v0 file the
//! legacy import kept is written beside it before the action.
//!
//! The proposals are `device` ones carrying `service.restart`, a one-shot: the applier takes the
//! same begin, finish and reopen for it as for every action, and the stub ([`Gate`]) can hold it
//! mid-apply, let it end, or refuse it.

mod common;

use axum::http::StatusCode;
use common::{decision, state_service};
use node111::daemon::components::consent::ProblemWith;
use node111::daemon::dashboard::api_v1::{ApiConfig, ApiState, Problem};
use node111::daemon::dashboard::{routes, serve_listener, DashboardState};
use node111::daemon::devices::applier::{
    Applier, ApplierConfig, ApplierRequest, ApplyError, BoxFut, DecisionFile, DeviceLookup,
    OneShotError, OneShots, SpineProbe,
};
use node111::daemon::devices::registry::TargetError;
use node111::daemon::state::legacy;
use node111::daemon::state::service::{
    Class, Protected, StateService, DECIDED, DECISIONS_NS, PENDING, PROPOSALS_NS,
};
use node111::daemon::state::spool::{self, UNDECIDED};
use node111::daemon::state::{db_path, NodeState};
use node111::daemon::transport::rnstatus::Rnstatus;
use node111::daemon::transport::{config, interfaces, posture::Spine};
use node111::daemon::DaemonLayout;
use node111::util::run::{Output, Runner};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const OWN: &str = "abababababababababababababababababababababababababababababababab";

/// The one-shot the proposals carry: counted, held while the gate is shut, `gateway` refused.
struct Gate {
    root: PathBuf,
    ran: AtomicUsize,
    /// The older release's decision files that stood when the last one ran.
    kept: Mutex<Vec<String>>,
    open: tokio::sync::Semaphore,
}

impl OneShots for Gate {
    fn identify<'a>(&'a self, _: &'a str) -> BoxFut<'a, Result<Value, OneShotError>> {
        Box::pin(async { Err(OneShotError::Failed("not used".into())) })
    }

    fn restart<'a>(&'a self, id: &'a str) -> BoxFut<'a, Result<Value, OneShotError>> {
        Box::pin(async move {
            if id == "gateway" {
                let p = Problem::new(StatusCode::CONFLICT, "not_supervised", "Not supervised.");
                return Err(OneShotError::Refused(ProblemWith::new(p)));
            }
            *self.kept.lock().unwrap() = names(&self.root.join(KEPT).join("decisions"));
            self.ran.fetch_add(1, SeqCst);
            self.open.acquire().await.unwrap().forget();
            Ok(json!({ "restarting": true }))
        })
    }
}

struct NoDevices;

impl DeviceLookup for NoDevices {
    fn serial_port(&self, _: &str) -> Result<String, TargetError> {
        Err(TargetError::NotFound)
    }
}

/// No program runs here: a one-shot reads no `rnstatus`.
struct NoRunner;

impl Runner for NoRunner {
    fn run(&self, program: &str, _: &[&str]) -> anyhow::Result<Output> {
        anyhow::bail!("{program} is not run")
    }
    fn run_as(&self, _: &str, program: &str, _: &[&str]) -> anyhow::Result<Output> {
        anyhow::bail!("{program} is not run")
    }
}

/// A `111d` API on `root` over `svc`: every route, and Layer 6's applier in ext as the daemon wires
/// it (its decision records through [`DecisionFile`]).
struct Node {
    api: Arc<ApiState>,
    gate: Arc<Gate>,
    applier: Arc<Applier>,
    port: u16,
}

/// `svc` in ext (`None`: no store was started).
async fn node(root: &Path, svc: Option<&StateService>) -> Node {
    let layout = DaemonLayout {
        root: root.to_path_buf(),
        etc: root.join("etc"),
    };
    let st = layout.state_dir();
    std::fs::create_dir_all(&st).unwrap();
    let mut dash = DashboardState::new("2026.12.24");
    dash.node_id = Some(OWN.into());
    let api = ApiState::new(
        Arc::new(RwLock::new(dash)),
        ApiConfig::new(layout.clone(), false),
    );
    if let Some(svc) = svc {
        api.insert_ext(svc.clone());
    }
    let startup = interfaces::startup(&st, &st.join("devices.json"), &config::config_path(&layout));
    let rnstatus = Arc::new(Rnstatus::new(Arc::new(NoRunner), root));
    let spine = Spine::new(layout, startup, rnstatus, false, None);
    let gate = Arc::new(Gate {
        root: root.to_path_buf(),
        ran: AtomicUsize::new(0),
        kept: Mutex::default(),
        open: tokio::sync::Semaphore::new(0),
    });
    let applier = Applier::new(
        Arc::clone(&spine),
        Arc::new(SpineProbe::new(spine, None, None)),
        Arc::new(NoDevices),
        Arc::clone(&gate) as Arc<dyn OneShots>,
        Arc::new(DecisionFile::production(&api)),
        ApplierConfig::default(),
    );
    api.insert_ext(Arc::clone(&applier));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(serve_listener(listener, routes::app(Arc::clone(&api))));
    Node {
        api,
        gate,
        applier,
        port,
    }
}

/// One request from trusted loopback, off the runtime's workers: its status and JSON body.
async fn http(port: u16, method: &'static str, path: String, body: Option<Value>) -> (u16, Value) {
    tokio::task::spawn_blocking(move || {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        c.write_all(head.as_bytes()).unwrap();
        let mut raw = String::new();
        c.read_to_string(&mut raw).unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap())
    })
    .await
    .unwrap()
}

impl Node {
    async fn get(&self, id: &str) -> (u16, Value) {
        http(self.port, "GET", format!("/api/v1/proposals/{id}"), None).await
    }

    async fn list(&self, status: &str) -> (u16, Value) {
        let path = format!("/api/v1/proposals?status={status}");
        http(self.port, "GET", path, None).await
    }

    fn decide(&self, id: &str, d: &str) -> impl std::future::Future<Output = (u16, Value)> {
        let path = format!("/api/v1/proposals/{id}/decision");
        http(self.port, "POST", path, Some(json!({ "decision": d })))
    }

    fn ran(&self) -> usize {
        self.gate.ran.load(SeqCst)
    }

    async fn until_ran(&self, n: usize) {
        let start = Instant::now();
        while self.ran() < n {
            assert!(start.elapsed() < Duration::from_secs(20), "never ran");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// The agent's spool write (§2.4 rule 1).
fn propose(root: &Path, id: &str, kind: &str, body: &str) {
    let dir = root.join("agent/proposals");
    std::fs::create_dir_all(&dir).unwrap();
    let v = json!({"schema": 1, "id": id, "node_id": OWN, "task_id": null, "kind": kind,
        "title": format!("t {id}"), "body": body, "created_at": "2026-12-24T09:00:00Z"});
    std::fs::write(dir.join(format!(".tmp-{id}")), v.to_string()).unwrap();
    std::fs::rename(
        dir.join(format!(".tmp-{id}")),
        dir.join(format!("{id}.json")),
    )
    .unwrap();
}

fn restart_of(service: &str) -> String {
    json!({"why": "test", "actions": [{"action": "service.restart", "service_id": service}]})
        .to_string()
}

fn propose_restart(root: &Path, id: &str, service: &str) {
    propose(root, id, "device", &restart_of(service));
}

fn state_of(svc: &StateService, ns: &str, id: &str) -> Option<String> {
    svc.get(ns, id).unwrap().map(|r| r.state)
}

/// Where the legacy import keeps the older release's files (§2.5).
const KEPT: &str = "agent/legacy-v0";

/// The file names in `dir`, sorted; none when it does not stand.
fn names(dir: &Path) -> Vec<String> {
    let read = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut names: Vec<String> = read
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn json_at(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// The update guard's move back (§13.6 (3), row L4's), faked: what it does to the agent's files.
fn revert(root: &Path) {
    for sub in ["proposals", "decisions"] {
        let kept = root.join(KEPT).join(sub);
        std::fs::create_dir_all(root.join("agent").join(sub)).unwrap();
        for name in names(&kept) {
            std::fs::rename(kept.join(&name), root.join("agent").join(sub).join(&name)).unwrap();
        }
    }
}

/// Nothing under `agent/` but the (empty) proposals spool: no decision file, no proposal left.
fn assert_no_agent_file(root: &Path) {
    assert!(!root.join("agent/decisions").exists(), "a decision file");
    let left = std::fs::read_dir(root.join("agent/proposals")).unwrap();
    assert_eq!(left.count(), 0, "a proposal left in the spool");
}

/// G13 (12): the pending record is there before the action runs and reads through the GET
/// (`{pending: true}`), a reclaim leaves it, the result replaces it, and only then may a reclaim
/// take the proposal, with its decision. No file under `agent/decisions/` at any step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_accept_writes_the_pending_record_then_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let svc = state_service(root);
    // what row D11 declares: an undecided proposal is never reclaimed (a pending decision never is)
    for (ns, state) in [(PROPOSALS_NS, UNDECIDED), (DECISIONS_NS, PENDING)] {
        let keep = Protected::States(vec![state.into()]);
        svc.declare(ns, keep).unwrap();
    }
    let n = node(root, Some(&svc)).await;
    propose_restart(root, "prop-open", "agent");
    propose_restart(root, "prop-run", "agent");
    let (status, p) = n.get("prop-run").await;
    assert_eq!((status, &p["decision"]), (200, &Value::Null));

    let accept = tokio::spawn(n.decide("prop-run", "accepted"));
    n.until_ran(1).await;
    // mid-apply
    let (status, p) = n.get("prop-run").await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["decision"]["decision"], "accepted");
    assert_eq!(p["decision"]["applied"], json!({ "pending": true }));
    assert_eq!(
        state_of(&svc, DECISIONS_NS, "prop-run").as_deref(),
        Some(PENDING)
    );
    let (_, open) = n.list("open").await;
    assert_eq!(open["proposals"].as_array().unwrap().len(), 1, "{open}");
    svc.reclaim(Class::Agent, u64::MAX).unwrap();
    assert!(decision(&svc, "prop-run").is_some(), "a pending decision");
    assert!(svc.get(PROPOSALS_NS, "prop-run").unwrap().is_some());

    n.gate.open.add_permits(1);
    let (status, answer) = accept.await.unwrap();
    assert_eq!(status, 200, "{answer}");
    let (_, p) = n.get("prop-run").await;
    assert_eq!(p["decision"], answer["decision"], "the GET as the POST");
    let applied = &p["decision"]["applied"];
    assert_eq!(applied["applied"], true, "{p}");
    assert!(applied["pending"].is_null(), "{p}");
    assert_eq!(
        applied["actions"][0]["result"],
        json!({ "restarting": true })
    );
    // the record's shape is the file's it replaces
    let rec = decision(&svc, "prop-run").unwrap();
    let at = p["decision"]["at"].clone();
    let whole = json!({"schema": 1, "decision": "accepted", "at": at, "applied": applied});
    assert_eq!(rec, whole);
    for ns in [DECISIONS_NS, PROPOSALS_NS] {
        assert_eq!(state_of(&svc, ns, "prop-run").as_deref(), Some(DECIDED));
    }
    assert_no_agent_file(root);

    svc.reclaim(Class::Agent, u64::MAX).unwrap();
    assert!(svc.get(PROPOSALS_NS, "prop-run").unwrap().is_none());
    assert!(decision(&svc, "prop-run").is_none(), "with its proposal");
    assert_eq!(
        state_of(&svc, PROPOSALS_NS, "prop-open").as_deref(),
        Some(UNDECIDED),
        "never an undecided one"
    );
}

/// G13 (12): an apply refused before anything ran removes the pending record through
/// `decision_reopen`: the proposal is open again, in the state a reclaim leaves, and decidable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_apply_is_reopened() {
    let dir = tempfile::tempdir().unwrap();
    let svc = state_service(dir.path());
    let n = node(dir.path(), Some(&svc)).await;
    propose_restart(dir.path(), "prop-refused", "gateway");
    let (status, p) = n.decide("prop-refused", "accepted").await;
    assert_eq!((status, &p["code"]), (409, &json!("not_supervised")), "{p}");
    assert!(decision(&svc, "prop-refused").is_none());
    assert_eq!(
        state_of(&svc, PROPOSALS_NS, "prop-refused").as_deref(),
        Some(UNDECIDED)
    );
    let (_, p) = n.get("prop-refused").await;
    assert_eq!(p["decision"], Value::Null);
    let (status, p) = n.decide("prop-refused", "dismissed").await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["decision"]["decision"], "dismissed");
    assert!(p["decision"].get("applied").is_none(), "nothing to apply");
    assert_no_agent_file(dir.path());
}

/// §3 J9: the applier called without the route writes the same record through the same calls, and a
/// present one is never a second apply.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_applier_writes_through_the_same_calls() {
    let dir = tempfile::tempdir().unwrap();
    let svc = state_service(dir.path());
    let n = node(dir.path(), Some(&svc)).await;
    n.gate.open.add_permits(2);
    let req = |id: &str| ApplierRequest::from_body(id, &restart_of("agent")).unwrap();
    let report = n.applier.apply(req("prop-direct")).await.unwrap();
    let rec = decision(&svc, "prop-direct").unwrap();
    assert_eq!(rec["applied"], serde_json::to_value(&report).unwrap());
    let e = n.applier.apply(req("prop-direct")).await.unwrap_err();
    assert!(matches!(e, ApplyError::AlreadyDecided), "{e:?}");
    // a dismissal through the routes' own writer guards it as well
    propose_restart(dir.path(), "prop-no", "agent");
    assert_eq!(n.decide("prop-no", "dismissed").await.0, 200);
    let e = n.applier.apply(req("prop-no")).await.unwrap_err();
    assert!(matches!(e, ApplyError::AlreadyDecided), "{e:?}");
    assert_eq!(n.ran(), 1);
    assert!(!dir.path().join("agent/decisions").exists());
}

/// Two humans at once: the store's own check lets one decision through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_decisions_record_one() {
    let dir = tempfile::tempdir().unwrap();
    let svc = state_service(dir.path());
    let n = node(dir.path(), Some(&svc)).await;
    propose(dir.path(), "prop-race", "chat", "b");
    let calls: Vec<_> = (0..8)
        .map(|i| {
            let d = if i % 2 == 0 { "accepted" } else { "dismissed" };
            tokio::spawn(n.decide("prop-race", d))
        })
        .collect();
    let mut won = Vec::new();
    for c in calls {
        let (status, body) = c.await.unwrap();
        match status {
            200 => won.push(body["decision"].clone()),
            _ => assert_eq!((status, &body["code"]), (409, &json!("already_decided"))),
        }
    }
    assert_eq!(won.len(), 1);
    assert_eq!(n.get("prop-race").await.1["decision"], won[0]);
}

/// §4.5: a decision is written while its class is `full`, so a human can always decide.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_class_still_takes_a_decision() {
    let dir = tempfile::tempdir().unwrap();
    let svc = state_service(dir.path());
    let n = node(dir.path(), Some(&svc)).await;
    svc.set_full(Class::Agent, true);
    propose(dir.path(), "prop-full", "chat", "b");
    let (status, p) = n.decide("prop-full", "accepted").await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(
        state_of(&svc, PROPOSALS_NS, "prop-full").as_deref(),
        Some(DECIDED)
    );
}

/// §2.4 rule 5: with the store unavailable (no key) or never started, the decision route answers
/// `503 store_unavailable` and applies nothing, and the proposals stay in the spool; the two GETs
/// keep to the answers the contract gives them (200 and an empty list; 404, the reason as its
/// detail); the applier refuses the same way on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_store_unavailable_nothing_is_applied() {
    for started in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let closed = StateService::of(Arc::new(NodeState::without_key(root, "no identity")));
        let n = node(root, started.then_some(&closed)).await;
        n.gate.open.add_permits(8);
        propose_restart(root, "prop-dev", "agent");
        propose(root, "prop-chat", "chat", "b");
        for id in ["prop-dev", "prop-chat"] {
            for d in ["accepted", "dismissed"] {
                let (status, p) = n.decide(id, d).await;
                assert_eq!((status, &p["code"]), (503, &json!("store_unavailable")));
            }
            let (status, p) = n.get(id).await;
            assert_eq!((status, &p["code"]), (404, &json!("not_found")), "{p}");
            let why = ["was not started", "no identity"][usize::from(started)];
            assert!(p["detail"].as_str().unwrap().contains(why), "{p}");
            assert!(root.join(format!("agent/proposals/{id}.json")).exists());
        }
        for status in ["open", "decided", "all"] {
            let empty = json!({"schema": 1, "proposals": []});
            assert_eq!(n.list(status).await, (200, empty), "{status}");
        }
        let req = ApplierRequest::from_body("prop-dev", &restart_of("agent")).unwrap();
        let e = n.applier.apply(req).await.unwrap_err();
        assert!(matches!(e, ApplyError::Unavailable(_)), "{e:?}");
        let p = e.problem().problem;
        assert_eq!((p.status, p.code), (503, "store_unavailable"));
        assert_eq!(n.ran(), 0, "nothing applied");
        assert!(!root.join("agent/decisions").exists());
        assert!(!db_path(root).exists());
        assert_eq!(
            n.api.events.head(),
            n.api.events.base(),
            "no decision published"
        );
    }
}

/// §2.4 rule 5: a `kind: message` proposal's outbound text is the store's from its ingest on: the
/// routes answer it, and no file under the root holds it in plaintext.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_messages_text_is_read_from_the_store_alone() {
    fn holds(dir: &Path, needle: &[u8]) -> bool {
        std::fs::read_dir(dir).unwrap().flatten().any(|e| {
            let path = e.path();
            if path.is_dir() {
                return holds(&path, needle);
            }
            let bytes = std::fs::read(&path).unwrap();
            bytes.windows(needle.len()).any(|w| w == needle)
        })
    }
    let text = "the words nobody reads off the flash";
    let dir = tempfile::tempdir().unwrap();
    let svc = state_service(dir.path());
    let n = node(dir.path(), Some(&svc)).await;
    let body = format!("to: {OWN}\n\n{text}");
    propose(dir.path(), "prop-msg", "message", &body);
    assert!(holds(dir.path(), text.as_bytes()), "the agent's file");
    assert_eq!(n.get("prop-msg").await.1["body"], body);
    assert_eq!(n.list("open").await.1["proposals"][0]["body"], body);
    assert_no_agent_file(dir.path());
    assert!(!holds(dir.path(), text.as_bytes()), "ingested, encrypted");
}

/// Set for the child of [`a_writer_killed_after_the_pending_record_never_applies_twice`]: its root.
const CHILD_ROOT: &str = "DECISION_STORE_CHILD_ROOT";

/// The daemon that dies: it accepts `prop-crash` and hangs inside the action. Run as a child only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_writer_that_is_killed() {
    let Some(root) = std::env::var_os(CHILD_ROOT) else {
        return;
    };
    let root = Path::new(&root);
    let svc = state_service(root);
    let n = node(root, Some(&svc)).await;
    let _accept = tokio::spawn(n.decide("prop-crash", "accepted"));
    n.until_ran(1).await;
    std::fs::write(root.join("mid-apply"), "").unwrap();
    tokio::time::sleep(Duration::from_secs(120)).await;
}

/// G13 (12), the `kill -9` of Layer 6's G5 (`6-transport/verify/devices.sh`) with the record read
/// while no daemon runs: a process killed inside the apply leaves the record `applied: {pending:
/// true}` in its store; reopened with its key, the proposal reads decided and half-applied, and a
/// retried accept answers `409 already_decided`, applies nothing and leaves the record as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writer_killed_after_the_pending_record_never_applies_twice() {
    use std::os::unix::process::ExitStatusExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    propose_restart(root, "prop-crash", "agent");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "the_writer_that_is_killed"])
        .env(CHILD_ROOT, root)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !root.join("mid-apply").exists() && start.elapsed() < Duration::from_secs(60) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(root.join("mid-apply").exists(), "the child applied");
    assert_eq!(status.signal(), Some(libc::SIGKILL));

    // no daemon runs: the store alone, reopened with its key
    let svc = state_service(root);
    let held = svc.get(DECISIONS_NS, "prop-crash").unwrap().unwrap();
    assert_eq!(held.state, PENDING);
    let rec = decision(&svc, "prop-crash").unwrap();
    assert_eq!(rec["decision"], "accepted");
    assert_eq!(rec["applied"], json!({ "pending": true }));

    // the daemon started again
    let n = node(root, Some(&svc)).await;
    n.gate.open.add_permits(1);
    let (status, p) = n.get("prop-crash").await;
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["decision"]["applied"], json!({ "pending": true }));
    let (status, p) = n.decide("prop-crash", "accepted").await;
    assert_eq!(
        (status, &p["code"]),
        (409, &json!("already_decided")),
        "{p}"
    );
    assert_eq!(n.ran(), 0, "never applied a second time");
    let now = svc.get(DECISIONS_NS, "prop-crash").unwrap().unwrap();
    assert_eq!(now, held, "the record unchanged");
    assert!(!root.join("agent/decisions").exists());
}

/// Row D8 (§2.5; §13.6 (3)): a decision on a proposal whose v0 file the import kept is written
/// beside it, in the older release's shape, before the action runs, and its result after; a refused
/// one leaves no file. So the files a revert moves back read decided there, and the import after it
/// changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revert_finds_the_decision_beside_its_proposal() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let svc = state_service(root);
    propose_restart(root, "prop-run", "agent");
    propose_restart(root, "prop-refused", "gateway");
    propose(root, "prop-no", "chat", "b");
    assert!(legacy::import(root, svc.store()).kept.is_empty());
    let kept = root.join(KEPT);
    assert_eq!(names(&kept.join("proposals")).len(), 3);

    let n = node(root, Some(&svc)).await;
    let accept = tokio::spawn(n.decide("prop-run", "accepted"));
    n.until_ran(1).await;
    assert_eq!(*n.gate.kept.lock().unwrap(), ["prop-run.json"], "before it");
    let file = kept.join("decisions/prop-run.json");
    let pending = json_at(&file);
    assert_eq!(pending["applied"], json!({ "pending": true }), "{pending}");
    n.gate.open.add_permits(1);
    assert_eq!(accept.await.unwrap().0, 200);
    assert_eq!(json_at(&file), decision(&svc, "prop-run").unwrap());
    assert_eq!(json_at(&file)["applied"]["applied"], true);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&file), mode(&kept.join("decisions"))), (0o600, 0o700));

    assert_eq!(n.decide("prop-refused", "accepted").await.0, 409);
    assert_eq!(
        names(&kept.join("decisions")),
        ["prop-run.json"],
        "reopened"
    );
    assert_eq!(n.decide("prop-no", "dismissed").await.0, 200);
    let no = json_at(&kept.join("decisions/prop-no.json"));
    assert_eq!(no, decision(&svc, "prop-no").unwrap());
    assert!(no.get("applied").is_none(), "{no}");
    // one of this release alone has no such file
    propose(root, "prop-new", "chat", "b");
    assert_eq!(n.decide("prop-new", "accepted").await.0, 200);
    assert_eq!(
        names(&kept.join("decisions")),
        ["prop-no.json", "prop-run.json"]
    );
    assert_no_agent_file(root);

    let ids = ["prop-run", "prop-refused", "prop-no", "prop-new"];
    let held = || {
        let of = |ns: &'static str| ids.map(|id| svc.get(ns, id).unwrap());
        (of(PROPOSALS_NS), of(DECISIONS_NS))
    };
    let before = held();
    revert(root);
    let r = legacy::import(root, svc.store());
    assert_eq!((r.kept, r.stopped), (vec![], None));
    assert_eq!(
        held(),
        before,
        "the import after the revert changes nothing"
    );
    assert_eq!(
        names(&kept.join("decisions")),
        ["prop-no.json", "prop-run.json"]
    );
}

/// Row D8: the same for a file the import could not move, which a revert reads where it stands; the
/// next start's import takes the two together.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decision_goes_beside_a_proposal_the_import_left() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let svc = state_service(root);
    propose_restart(root, "prop-left", "agent");
    std::os::unix::fs::symlink("/nonexistent", root.join(KEPT)).unwrap();
    assert!(legacy::import(root, svc.store()).leaves_spool_files());
    spool::keep_standing(root);
    let n = node(root, Some(&svc)).await;
    n.gate.open.add_permits(1);
    assert_eq!(n.decide("prop-left", "accepted").await.0, 200);
    assert_eq!(names(&root.join("agent/proposals")), ["prop-left.json"]);
    let rec = decision(&svc, "prop-left").unwrap();
    assert_eq!(json_at(&root.join("agent/decisions/prop-left.json")), rec);
    let (status, p) = n.decide("prop-left", "accepted").await;
    assert_eq!(
        (status, &p["code"]),
        (409, &json!("already_decided")),
        "{p}"
    );
    assert_eq!(n.ran(), 1);

    std::fs::remove_file(root.join(KEPT)).unwrap();
    assert!(legacy::import(root, svc.store()).kept.is_empty());
    for sub in ["proposals", "decisions"] {
        assert!(names(&root.join("agent").join(sub)).is_empty(), "{sub}");
        assert_eq!(names(&root.join(KEPT).join(sub)), ["prop-left.json"]);
    }
    assert_eq!(decision(&svc, "prop-left").unwrap(), rec);
}

/// Row D8: with that file unwritten a revert would apply the proposal again, so nothing is applied
/// and the proposal is open as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decision_whose_older_file_cannot_be_written_applies_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let svc = state_service(root);
    propose_restart(root, "prop-run", "agent");
    assert!(legacy::import(root, svc.store()).kept.is_empty());
    let blocked = root.join(KEPT).join("decisions");
    std::fs::write(&blocked, "").unwrap();
    let n = node(root, Some(&svc)).await;
    n.gate.open.add_permits(1);
    let (status, p) = n.decide("prop-run", "accepted").await;
    assert_eq!((status, &p["code"]), (500, &json!("internal")), "{p}");
    assert_eq!(n.ran(), 0);
    assert_eq!(decision(&svc, "prop-run"), None);
    // a decision that applies nothing: the same
    let (status, p) = n.decide("prop-run", "dismissed").await;
    assert_eq!((status, &p["code"]), (500, &json!("internal")), "{p}");
    assert_eq!(decision(&svc, "prop-run"), None);
    assert_eq!(n.list("open").await.1["proposals"][0]["id"], "prop-run");
    std::fs::remove_file(&blocked).unwrap();
    assert_eq!(n.decide("prop-run", "accepted").await.0, 200);
    assert_eq!(n.ran(), 1);
}
