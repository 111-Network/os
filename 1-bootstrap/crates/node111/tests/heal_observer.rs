//! Layer 9 row D10 (`9-evolution/README.md` §3.1, §3.4 rules 2 and 3; §20 G19 (1) and (9)): the
//! observer over real supervised children (shells that exec `sleep`, killed by signal), the real
//! `Supervised` and `Components` control lists and a real `ApiState`; the incidents are read from
//! the table it holds. Only the recovery window is shortened. Row D11 (§3.4 rule 1 and its table,
//! §18.2; G19 (2), (13)'s `store_full` half and (14)): the services registry ticked with injected
//! facts, the health struct, and the `incident` frames on the bus. Row D13 (§2.1, §5.1 T0, §6.3;
//! G21 (2)'s T0 half, (6)'s `observe` half and (10)'s no-playbook half): T0 over the shipped
//! playbooks and over ones whose facts the test moves. Hermetic: temp roots, no port but a loopback
//! one of the system's choosing that stands for the agent's and hears nothing; every child is
//! stopped on the way out (and dies with the test process otherwise). The orders of events a real
//! child cannot fix are `src/daemon/heal/observer.rs`'s own tests.

use node111::daemon::components::manifest::{self, Component};
use node111::daemon::components::registry::ComponentState;
use node111::daemon::components::runner::RunnerConfig;
use node111::daemon::components::{Components, ComponentsConfig, Dependencies, Wiring};
use node111::daemon::dashboard::api_v1::events::Frame;
use node111::daemon::dashboard::api_v1::relay::RelayConfig;
use node111::daemon::dashboard::{ApiConfig, ApiState, DashboardState};
use node111::daemon::heal::diagnose::{self, unable_to_diagnose};
use node111::daemon::heal::facts::DaemonFacts;
use node111::daemon::heal::incident::{
    Closing, EvidenceKind, Fingerprint, IncidentState, Mark, Occurrence, Outcome, Severity,
};
use node111::daemon::heal::observer::{self, Observer, Table};
use node111::daemon::heal::playbook::eval::Facts as Reads;
use node111::daemon::heal::settings::{Autonomy, HealSettings, Setting};
use node111::daemon::intelligence::ChildDisplay;
use node111::daemon::ports::PortTable;
use node111::daemon::relay::gateway::GatewayFacts;
use node111::daemon::services::{
    tick_and_publish, ChildFacts, FabricFacts, Facts, MeshmudFacts, RadioFacts, Registry,
    RnodeBound, ServiceId, ServiceState, Supervised,
};
use node111::daemon::supervise::{
    spawn_child, BackoffPolicy, ChildControl, ChildHandle, ChildSpec, ChildState,
};
use node111::daemon::DaemonLayout;
use node111::testkit::MockRunner;
use node111::util::hash::sha256_bytes;
use node111::util::run::Output;
use std::collections::BTreeSet;
use std::future::pending;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(20);
/// A recovery window no test waits out.
const LONG: Duration = Duration::from_secs(600);
const GRACE: Duration = Duration::from_secs(5);

/// A supervised stand-in for a service's program. The back-off is short; the crash-loop rule (5
/// exits in 60 s) is the supervisor's own.
fn stub(name: &str) -> ChildHandle {
    stub_after(name, 20)
}

/// [`stub`] with a back-off of `ms`, 20 % either way.
fn stub_after(name: &str, ms: u64) -> ChildHandle {
    spawn_child(ChildSpec {
        name: name.into(),
        program: "/bin/sleep".into(),
        args: vec!["300".into()],
        env: vec![],
        backoff: BackoffPolicy {
            initial_ms: ms,
            max_ms: ms,
            ..BackoffPolicy::default()
        },
        stdout_log: None,
    })
}

struct Node {
    dir: tempfile::TempDir,
    api: Arc<ApiState>,
}

impl Node {
    fn new() -> Node {
        let dir = tempfile::tempdir().unwrap();
        let layout = DaemonLayout {
            root: dir.path().to_path_buf(),
            etc: dir.path().join("etc"),
        };
        let mut cfg = ApiConfig::new(layout, false);
        cfg.persist_auth = false;
        let mut dash = DashboardState::new("t");
        dash.components.identity = true;
        let dash = Arc::new(RwLock::new(dash));
        Node {
            dir,
            api: ApiState::new(dash, cfg),
        }
    }

    fn observe(&self, window: Duration) -> Observer {
        observer::spawn_with_window(&self.api, Arc::new(|| 3), pending(), window)
    }

    /// Every incident held.
    fn incidents(&self) -> Vec<Seen> {
        Table::of(&self.api)
            .lock()
            .iter()
            .map(|i| {
                let fp = i.fingerprint();
                assert_eq!(fp.reason_code(), "child_exit");
                let exits: Vec<String> = i
                    .evidence()
                    .iter()
                    .map(|e| {
                        assert_eq!(
                            (e.kind(), e.reference()),
                            (EvidenceKind::Exit, fp.subject())
                        );
                        e.excerpt().to_string()
                    })
                    .collect();
                assert_eq!(exits.len(), 1, "one `exit` entry, its last facts");
                Seen {
                    of: (fp.layer(), fp.subject().to_string()),
                    count: i.count(),
                    severity: i.severity(),
                    state: i.state(),
                    outcome: i.outcome(),
                    exit: exits[0].clone(),
                    held_ms: i.closed().map(|c| c.mono_ms() - i.last().mono_ms()),
                }
            })
            .collect()
    }

    /// The one incident, once `done` accepts it.
    async fn one(&self, what: &str, done: impl Fn(&Seen) -> bool) -> Seen {
        wait_for(what, || {
            let all = self.incidents();
            assert!(all.len() <= 1, "{what}: {all:?}");
            all.into_iter().next().filter(|i| done(i))
        })
        .await
    }
}

/// An incident as these tests read it.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    of: (u8, String),
    count: u64,
    severity: Severity,
    state: IncidentState,
    outcome: Outcome,
    exit: String,
    /// From its last occurrence to its close.
    held_ms: Option<u64>,
}

async fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = tokio::time::Instant::now() + LIMIT;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(tokio::time::Instant::now() < end, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The child up with a pid, `exits` exits behind it.
async fn up(c: &ChildControl, exits: u64) -> i32 {
    wait_for("the child is up", || {
        let up = c.state() == ChildState::Running && c.exits().borrow().seq == exits;
        c.pid().filter(|_| up)
    })
    .await as i32
}

fn signal(pid: i32, sig: i32) {
    // SAFETY: a plain syscall on a child of this process that its supervisor has not reaped yet
    assert_eq!(unsafe { libc::kill(pid, sig) }, 0, "kill -{sig} {pid}");
}

/// Kill it from outside, `exits` exits behind it.
async fn crash(c: &ChildControl, exits: u64) {
    signal(up(c, exits).await, libc::SIGKILL);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sigkill_opens_one_incident_that_closes_once_the_child_held_running() {
    let n = Node::new();
    let agent = stub("111-agent");
    Supervised::default()
        .with(ServiceId::Agent, Some(agent.control()))
        .publish(&n.api);
    let window = Duration::from_millis(1_500);
    let obs = n.observe(window);
    crash(&agent, 0).await;
    let i = n.one("the incident", |_| true).await;
    assert_eq!(
        i,
        Seen {
            of: (3, "agent".into()),
            count: 1,
            severity: Severity::Warning,
            state: IncidentState::Open,
            outcome: Outcome::Open,
            exit: "signal 9; restarts in window: 1".into(),
            held_ms: None,
        }
    );
    up(&agent, 1).await;
    let i = n
        .one("the close", |i| i.state == IncidentState::Closed)
        .await;
    assert_eq!((i.count, i.outcome), (1, Outcome::SelfRecovered));
    assert!(
        i.held_ms.unwrap() >= window.as_millis() as u64,
        "never before the window: {i:?}"
    );
    obs.stop().await;
    agent.stop_and_wait(GRACE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_loop_is_one_incident_degraded_then_recovered_after_a_restart() {
    let n = Node::new();
    // the program's name is never the subject: llama-server is `model`
    let model = stub("llama-server");
    Supervised::default()
        .with(ServiceId::Model, Some(model.control()))
        .publish(&n.api);
    let obs = n.observe(Duration::from_secs(3));
    for k in 0..5 {
        crash(&model, k).await;
    }
    let i = n
        .one("five exits and Degraded", |i| {
            i.count == 5 && i.severity == Severity::Error
        })
        .await;
    assert_eq!(model.state(), ChildState::Degraded);
    assert_eq!(i.of, (3, "model".to_string()));
    assert_eq!(i.state, IncidentState::Open);
    assert_eq!(i.exit, "signal 9; restarts in window: 5");
    // terminal until a restart request; the restart itself counts nothing
    assert!(model.restart(GRACE).await);
    up(&model, 5).await;
    let i = n
        .one("the close", |i| i.state == IncidentState::Closed)
        .await;
    assert_eq!(
        (i.count, i.severity, i.outcome),
        (5, Severity::Error, Outcome::SelfRecovered)
    );
    assert!(i.held_ms.unwrap() >= 3_000, "{i:?}");
    obs.stop().await;
    model.stop_and_wait(GRACE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_requested_restart_and_a_stop_open_nothing() {
    let n = Node::new();
    let (agent, rnsd) = (stub("111-agent"), stub("rnsd"));
    Supervised::default()
        .with(ServiceId::Agent, Some(agent.control()))
        .with(ServiceId::Transport, Some(rnsd.control()))
        .publish(&n.api);
    let obs = n.observe(LONG);
    up(&agent, 0).await;
    assert!(agent.restart(GRACE).await);
    up(&agent, 1).await;
    agent.stop_and_wait(GRACE).await;
    assert_eq!(agent.exits().borrow().seq, 2);
    // a crash after both: once it is read, so were they
    crash(&rnsd, 0).await;
    let i = n.one("rnsd's incident alone", |_| true).await;
    assert_eq!(i.of, (6, "transport".to_string()));
    obs.stop().await;
    rnsd.stop_and_wait(GRACE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemons_stop_signal_ends_it_before_a_child_signalled_with_it() {
    let n = Node::new();
    let agent = stub("111-agent");
    Supervised::default()
        .with(ServiceId::Agent, Some(agent.control()))
        .publish(&n.api);
    let (stop, stopping) = tokio::sync::oneshot::channel::<()>();
    let tick: observer::Tick = Arc::new(|| 3);
    let stopping = async move {
        let _ = stopping.await;
    };
    let obs = observer::spawn_with_window(&n.api, tick, stopping, LONG);
    let pid = up(&agent, 0).await;
    // `systemctl stop` without `KillMode=`: 111d's SIGTERM, then the child's, no stop flag set
    stop.send(()).unwrap();
    signal(pid, libc::SIGTERM);
    let mut exits = agent.exits();
    let facts = *exits.wait_for(|f| f.seq == 1).await.unwrap();
    assert_eq!((facts.signal, facts.requested), (Some(15), false));
    // time for a task still there to read it
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(n.incidents(), []);
    obs.stop().await;
    agent.stop_and_wait(GRACE).await;
}

/// A stop that signals the whole control group, seen before `111d` took its own signal: rnsd dead of
/// it, and its child stopped and dropped in the back-off, as a component's runner does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_dead_of_a_stop_signal_and_stopped_in_its_back_off_opens_nothing() {
    let n = Node::new();
    let (agent, rnsd) = (stub("111-agent"), stub_after("rnsd", 600_000));
    let base = Supervised::default().with(ServiceId::Agent, Some(agent.control()));
    base.clone()
        .with(ServiceId::Transport, Some(rnsd.control()))
        .publish(&n.api);
    let obs = n.observe(LONG);
    signal(up(&rnsd, 0).await, libc::SIGTERM);
    let mut state = rnsd.state_watch();
    state.wait_for(|s| *s == ChildState::Backoff).await.unwrap();
    let facts = *rnsd.exits().borrow();
    assert_eq!((facts.signal, facts.requested), (Some(15), false));
    rnsd.stop_and_wait(GRACE).await;
    assert_eq!(rnsd.exits().borrow().seq, 1, "no exit of its own");
    // time for the observer to find it stopped, on its list and then off it
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(n.incidents(), []);
    base.publish(&n.api);
    // a crash after it: once it is read, so was the list
    crash(&agent, 0).await;
    let i = n.one("the agent's incident alone", |_| true).await;
    assert_eq!(i.of, (3, "agent".to_string()));
    obs.stop().await;
    assert_eq!(n.incidents().len(), 1);
    agent.stop_and_wait(GRACE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_handed_over_at_run_time_is_observed_its_earlier_exits_counted() {
    let n = Node::new();
    let base = Supervised::default();
    base.publish(&n.api);
    let obs = n.observe(LONG);
    let (mud, reader) = (stub("meshmud"), stub("meshtastic-presence"));
    // two crashes before anyone watched it
    crash(&mud, 0).await;
    crash(&mud, 1).await;
    up(&mud, 2).await;
    assert_eq!(n.incidents(), []);
    base.clone()
        .with_children(ServiceId::Meshtastic, vec![mud.control(), reader.control()])
        .publish(&n.api);
    let i = n.one("meshmud's incident", |_| true).await;
    assert_eq!((i.of, i.count), ((5, "meshtastic".to_string()), 2));
    // the reader is the same service: the same incident
    crash(&reader, 0).await;
    let i = n.one("the reader's exit", |i| i.count == 3).await;
    assert_eq!(i.state, IncidentState::Open);
    // both dropped again: their stop is requested
    base.publish(&n.api);
    mud.stop_and_wait(GRACE).await;
    reader.stop_and_wait(GRACE).await;
    obs.stop().await;
    assert_eq!(n.incidents()[0].count, 3);
}

const BIN: &[u8] = b"#!/bin/sh\nexec sleep 300\n";

fn component(id: &str) -> Component {
    let toml = format!(
        r#"id = "{id}"
adapter = "app:{id}"
title = "Demo {id}"
[payload]
kind = "binary"
url = "https://example.invalid/dl/{id}-bin"
sha256 = "{sha}"
size = {size}
[run]
program = "{id}-bin"
health = "none"
[license]
spdx = "MPL-2.0"
read_at = "https://example.invalid/LICENSE"
notice = "This installs demo {id}."
"#,
        sha = sha256_bytes(BIN),
        size = BIN.len(),
    );
    let mut all = manifest::load(&[(format!("{id}.toml"), toml.into_bytes())]);
    assert_eq!(all.len(), 1, "the test declaration registers");
    all.pop().unwrap()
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

impl Node {
    /// `Components` over cached demo payloads, in ext.
    fn components(&self, list: Vec<Component>) -> Components {
        for c in &list {
            let cache = self.dir.path().join("cache/packages").join(&c.id);
            std::fs::create_dir_all(&cache).unwrap();
            std::fs::write(cache.join(format!("{}-bin", c.id)), BIN).unwrap();
        }
        let mut cfg = ComponentsConfig::new(self.dir.path());
        cfg.runner = RunnerConfig {
            retry: Duration::from_millis(50),
            retry_max: Duration::from_millis(200),
            settle: Duration::ZERO,
            grace: GRACE,
        };
        let wiring = Wiring {
            cmd: Arc::new(MockRunner::new(Vec::<(String, Output)>::new())),
            ports: Arc::new(PortTable::new()),
            deps: Arc::new(NoDeps),
            tick: Arc::new(|| 3),
        };
        let comps = Components::new(cfg, list, wiring);
        self.api.insert_ext(comps.clone());
        comps
    }
}

/// The inodes of this process's open sockets. The other tests' runtimes only duplicate the
/// process's one signal pipe (the same inode); a spawn holds a socket pair for its moment.
fn sockets() -> BTreeSet<String> {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|e| std::fs::read_link(e.ok()?.path()).ok())
        .map(|l| l.to_string_lossy().into_owned())
        .filter(|l| l.starts_with("socket:"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_component_enabled_at_run_time_is_observed_and_its_disable_opens_nothing() {
    let n = Node::new();
    let (one, two) = (component("demo"), component("other"));
    let comps = n.components(vec![one.clone(), two.clone()]);
    // a child running makes the process's signal pipe, before the sockets are listed
    let agent = stub("111-agent");
    up(&agent, 0).await;
    let before = sockets();
    let obs = n.observe(LONG);
    comps
        .enable("demo", Some(&one.notice_hash()))
        .await
        .unwrap();
    comps
        .enable("other", Some(&two.notice_hash()))
        .await
        .unwrap();
    let child = |id: &str| -> ChildControl {
        let list = comps.controls();
        let (_, c) = list.into_iter().find(|(i, _)| i == id).unwrap();
        c.expect("its runner has a child")
    };
    comps.disable("other").await.unwrap();
    crash(&child("demo"), 0).await;
    let i = n.one("demo's incident alone", |_| true).await;
    assert_eq!((i.of, i.count), ((6, "demo".to_string()), 1));
    assert_eq!(i.exit, "signal 9; restarts in window: 1");
    up(&child("demo"), 1).await;
    // no netlink socket, no listener: nothing stays open that was not
    wait_for("no socket opened", || {
        sockets().is_subset(&before).then_some(())
    })
    .await;
    comps.disable("demo").await.unwrap();
    obs.stop().await;
    assert_eq!(n.incidents()[0].count, 1, "its disable counted nothing");
    agent.stop_and_wait(GRACE).await;
}

// ---------------------------------------------------------------- the rows, the health, the frame

/// A node with a services registry, ticked with injected facts.
struct Rows {
    n: Node,
    registry: Arc<Registry>,
    bus: tokio::sync::broadcast::Receiver<Arc<Frame>>,
    obs: Option<Observer>,
}

impl Rows {
    /// Observed from before its first tick, which publishes `facts`.
    fn new(facts: &Facts) -> Rows {
        let n = Node::new();
        let registry = Arc::new(Registry::new());
        n.api.insert_ext(Arc::clone(&registry));
        let bus = n.api.events.subscribe(None).rx;
        let obs = Some(n.observe(LONG));
        assert!(tick_and_publish(&n.api, &registry, facts, "t0"));
        Rows {
            n,
            registry,
            bus,
            obs,
        }
    }

    /// The registry's own rule: a change is published at its second tick.
    fn publish(&self, facts: &Facts) {
        assert!(!tick_and_publish(&self.n.api, &self.registry, facts, "t"));
        assert!(tick_and_publish(&self.n.api, &self.registry, facts, "t"));
    }

    fn identity(&self, loaded: bool) {
        self.n.api.dash.write().unwrap().components.identity = loaded;
        let frame = serde_json::json!({"only": "a wake-up"});
        self.n.api.events.publish("status", &frame);
    }

    /// `layer subject reason count state outcome [kind ref: excerpt]…` of every incident.
    fn held(&self) -> Vec<String> {
        Table::of(&self.n.api)
            .lock()
            .iter()
            .map(|i| line(&serde_json::to_value(i).unwrap()))
            .collect()
    }

    /// The next `incident` frame's record.
    async fn frame(&mut self) -> String {
        loop {
            let f = tokio::time::timeout(LIMIT, self.bus.recv())
                .await
                .expect("an incident frame")
                .unwrap();
            if f.event == "incident" {
                return line(&serde_json::from_str(&f.data).unwrap());
            }
        }
    }

    /// No `incident` frame is left once the observer has read everything published so far.
    async fn quiet(&mut self) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        while let Ok(f) = self.bus.try_recv() {
            assert_ne!(f.event, "incident", "{}", f.data);
        }
    }

    async fn stop(&mut self) {
        self.obs.take().unwrap().stop().await;
    }
}

fn line(i: &serde_json::Value) -> String {
    let word = |v: &serde_json::Value| v.as_str().unwrap().to_string();
    let fp = &i["fingerprint"];
    let mut out = format!(
        "{} {} {} {} {} {}",
        fp["layer"],
        word(&fp["subject"]),
        word(&fp["reason_code"]),
        i["count"],
        word(&i["state"]),
        word(&i["outcome"])
    );
    for e in i["evidence"].as_array().unwrap() {
        let (kind, of, excerpt) = (word(&e["kind"]), word(&e["ref"]), word(&e["excerpt"]));
        out += &format!(" [{kind} {of}: {excerpt}]");
    }
    out
}

fn fabric(f: FabricFacts) -> Facts {
    Facts {
        fabric: Some(f),
        ..Facts::default()
    }
}

fn store_open() -> FabricFacts {
    FabricFacts {
        store_open: true,
        ..FabricFacts::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_in_error_opens_once_and_closes_when_it_leaves() {
    let radio = |down: Option<u64>| Facts {
        radio: RadioFacts {
            rnode: vec![RnodeBound {
                interface: "a-secret-name".into(),
                port: "/dev/ttyUSB0".into(),
                tty: "ttyUSB0".into(),
            }],
            rnsd_running: down.is_none(),
            down_for: down.map(Duration::from_secs),
            ..RadioFacts::default()
        },
        ..Facts::default()
    };
    let mut r = Rows::new(&radio(Some(1)));
    r.quiet().await;
    assert_eq!(r.held(), Vec::<String>::new(), "`starting` opens nothing");
    r.publish(&radio(Some(61)));
    // its codes and counters: no stanza name, no port, no message
    let evidence =
        "[service_record radio: state: error, reason_code: stack_down] [counters radio: down_for_sec: 61]";
    assert_eq!(
        r.frame().await,
        format!("6 radio stack_down 1 open open {evidence}")
    );
    // the row still down, its detail another every tick: the same incident, no frame
    for s in 62..70 {
        assert!(!tick_and_publish(
            &r.n.api,
            &r.registry,
            &radio(Some(s)),
            "t"
        ));
        r.n.api.events.publish("status", &serde_json::json!({}));
    }
    r.quiet().await;
    r.publish(&radio(None));
    let closed = format!("6 radio stack_down 1 closed self_recovered {evidence}");
    assert_eq!(r.frame().await, closed);
    r.quiet().await;
    // the same failure again is the same record
    r.publish(&radio(Some(90)));
    let f = r.frame().await;
    assert!(f.starts_with("6 radio stack_down 2 open open"), "{f}");
    assert_eq!(r.held(), [f]);
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unset_starting_and_child_codes_open_nothing() {
    // a gateway waiting for its carrier, no knowledge base, no code agent, a spawning agent
    let quiet = Facts {
        gateway: GatewayFacts {
            configured: true,
            enabled: true,
            answered: Some(false),
            pending: 4,
            ..GatewayFacts::default()
        },
        agent_binary: true,
        fabric: Some(store_open()),
        ..Facts::default()
    };
    let mut r = Rows::new(&quiet);
    let rows = r.registry.snapshot();
    let row = |id: ServiceId| {
        let row = rows.iter().find(|r| r.id == id).unwrap();
        (row.state, row.reason_code)
    };
    assert_eq!(
        row(ServiceId::Gateway),
        (ServiceState::Unset, "carrier_pending")
    );
    assert_eq!(row(ServiceId::Kb), (ServiceState::Unset, "kb_absent"));
    assert_eq!(row(ServiceId::Codeagent).0, ServiceState::Unset);
    // a crash-looping meshmud: its row is in `error`, its exits are the source
    let mud = |child_state| Facts {
        meshmud: Some(MeshmudFacts {
            child_state,
            bound: true,
            installed: true,
            board: Some("a board".into()),
            ..MeshmudFacts::default()
        }),
        agent: ChildFacts {
            display: child_state,
            ..ChildFacts::default()
        },
        ..quiet.clone()
    };
    for state in [ChildDisplay::Backoff, ChildDisplay::Degraded] {
        r.publish(&mud(state));
        let row = r.registry.get(ServiceId::Meshtastic).unwrap();
        assert_eq!(row.state, ServiceState::Error);
    }
    r.quiet().await;
    assert_eq!(r.held(), Vec::<String>::new());
    // the observer read them: a code of the table opens at once
    r.publish(&Facts {
        kb_payload_present: true,
        ..mud(ChildDisplay::Degraded)
    });
    let f = r.frame().await;
    assert!(f.starts_with("0 kb verify_failed 1 open"), "{f}");
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_identity_is_one_layer_2_incident_whichever_source_is_first() {
    let no_identity = fabric(FabricFacts {
        no_identity: true,
        ..FabricFacts::default()
    });
    let restore_pending = fabric(FabricFacts {
        restore_pending: true,
        ..store_open()
    });
    let well = fabric(store_open());
    for (row, code) in [
        (&no_identity, "no_identity"),
        (&restore_pending, "restore_pending"),
    ] {
        // the row first
        let mut r = Rows::new(&well);
        r.publish(row);
        let f = r.frame().await;
        assert_eq!(
            f,
            format!(
                "2 identity {code} 1 open open [service_record fabric: state: error, reason_code: {code}]"
            )
        );
        r.identity(false);
        r.quiet().await;
        assert_eq!(r.held(), [f], "no second one, and none of Layer 5");
        r.identity(true);
        r.publish(&well);
        let f = r.frame().await;
        let closed = format!("2 identity {code} 1 closed self_recovered");
        assert!(f.starts_with(&closed), "{f}");
        r.quiet().await;
        r.stop().await;
        // the health struct first
        let mut r = Rows::new(&well);
        r.identity(false);
        let f = r.frame().await;
        assert_eq!(
            f,
            "2 identity no_identity 1 open open [health health: identity: false, kb: false, \
             transport: down, updater_idle: true]"
        );
        r.publish(row);
        r.quiet().await;
        assert_eq!(r.held(), [f], "no second one, and none of Layer 5");
        r.publish(&well);
        r.quiet().await;
        r.identity(true);
        let f = r.frame().await;
        let closed = "2 identity no_identity 1 closed self_recovered";
        assert!(f.starts_with(closed), "{f}");
        r.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_store_opens_the_fabric_rows_incident_alone() {
    let full = |members| {
        fabric(FabricFacts {
            store_full: true,
            members: Some(members),
            ..store_open()
        })
    };
    let mut r = Rows::new(&full(3));
    let f = r.frame().await;
    assert_eq!(
        f,
        "5 fabric store_full 1 open open [service_record fabric: state: error, reason_code: \
         store_full] [counters fabric: members: 3, attributed_links: 0]"
    );
    assert!(!tick_and_publish(&r.n.api, &r.registry, &full(4), "t"));
    r.quiet().await;
    assert_eq!(r.held(), [f]);
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_childs_open_bump_and_close_are_a_frame_each() {
    let n = Node::new();
    let agent = stub("111-agent");
    Supervised::default()
        .with(ServiceId::Agent, Some(agent.control()))
        .publish(&n.api);
    let bus = n.api.events.subscribe(None).rx;
    let obs = Some(n.observe(Duration::from_secs(1)));
    let mut r = Rows {
        n,
        registry: Arc::new(Registry::new()),
        bus,
        obs,
    };
    for k in 0..2 {
        crash(&agent, k).await;
        let want = format!(
            "3 agent child_exit {n} open open [exit agent: signal 9; restarts in window: {n}]",
            n = k + 1
        );
        assert_eq!(r.frame().await, want);
    }
    let f = r.frame().await;
    let closed = "3 agent child_exit 2 closed self_recovered";
    assert!(f.starts_with(closed), "{f}");
    r.quiet().await;
    r.stop().await;
    agent.stop_and_wait(GRACE).await;
}

// ---------------------------------------------------------------- T0 and the ladder (row D13)

fn repository() -> &'static Path {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    crate_dir.ancestors().nth(3).unwrap()
}

impl Node {
    /// `text` is the running release's playbook `name`.
    fn playbook(&self, name: &str, text: &str) {
        let dir = self.dir.path().join("current/share/kb/playbooks");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }

    /// The playbook the repository ships under `name`.
    fn shipped(&self, name: &str) {
        let path = repository().join("0-knowledge/playbooks").join(name);
        self.playbook(name, &std::fs::read_to_string(path).unwrap());
    }

    /// A playbook for the agent's exits: `flag` when `state/flag` is there, `plain` when it is not.
    fn flagged(&self) {
        self.playbook("repair-agent-child-exit.md", FLAGGED);
        std::fs::create_dir_all(self.api.layout.state_dir()).unwrap();
    }

    fn flag(&self, there: bool) {
        let path = self.api.layout.state_dir().join("flag");
        if there {
            std::fs::write(path, "").unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }

    fn autonomy(&self, to: Autonomy) {
        let set = |s: &mut HealSettings| s.set(Setting::Autonomy(to)).map(drop);
        diagnose::settings(&self.api).update(set).unwrap();
    }

    /// A running agent that would take a task: what `111d` relays to its agent comes here.
    fn agent_api(&self) -> TcpListener {
        let api = TcpListener::bind("127.0.0.1:0").unwrap();
        api.set_nonblocking(true).unwrap();
        self.api.insert_ext(Arc::new(RelayConfig {
            base: Some(format!("http://{}", api.local_addr().unwrap())),
            ..RelayConfig::default()
        }));
        self.api.dash.write().unwrap().intelligence.agent = ChildDisplay::Running;
        api
    }

    /// Playbooks held for open incidents.
    fn playbooks_held(&self) -> usize {
        diagnose::library(&self.api).held()
    }

    /// The one incident's [`t0`] line and whether it reads `unable_to_diagnose`.
    fn t0(&self) -> (String, bool) {
        let table = Table::of(&self.api);
        let table = table.lock();
        let mut all = table.iter();
        let i = all.next().expect("an incident");
        assert!(all.next().is_none(), "one incident");
        (t0(&serde_json::to_value(i).unwrap()), unable_to_diagnose(i))
    }
}

const FLAGGED: &str = r#"### Checks

```toml
schema = 1
[match]
layer = 3
subject = "agent"
reason = "child_exit"
[[check]]
id = "there"
test = { p = "file_exists", root = "state", rel = "flag" }
[[check]]
id = "gone"
test = { p = "not", of = { p = "file_exists", root = "state", rel = "flag" } }
[[cause]]
id = "flag"
when = ["there"]
action = { action = "advise", text = "x" }
[[cause]]
id = "plain"
when = ["gone"]
action = { action = "advise", text = "x" }
```
"#;

/// `count: check=result… not cause… => cause by checks_satisfied` of an incident's JSON.
fn t0(i: &serde_json::Value) -> String {
    let word = |v: &serde_json::Value| v.as_str().unwrap().to_string();
    let mut out = format!("{}:", i["count"]);
    for c in i["checks"].as_array().unwrap() {
        out += &format!(" {}={}", word(&c["check_id"]), word(&c["result"]));
    }
    for c in i["ruled_out"].as_array().unwrap() {
        out += &format!(" not {}", word(c));
    }
    let d = &i["diagnosis"];
    if !d.is_null() {
        let (cause, by, how) = (word(&d["cause_id"]), word(&d["by"]), &d["confidence"]);
        out += &format!(" => {cause} {by} {}", how["checks_satisfied"]);
    }
    out
}

impl Rows {
    /// The agent supervised and observed; the registry is there and never ticked.
    fn agent(n: Node, agent: &ChildHandle, window: Duration) -> Rows {
        Supervised::default()
            .with(ServiceId::Agent, Some(agent.control()))
            .publish(&n.api);
        let registry = Arc::new(Registry::new());
        n.api.insert_ext(Arc::clone(&registry));
        let bus = n.api.events.subscribe(None).rx;
        let obs = Some(n.observe(window));
        Rows {
            n,
            registry,
            bus,
            obs,
        }
    }

    /// The next `incident` frame's [`t0`] line.
    async fn t0_frame(&mut self) -> String {
        loop {
            let f = tokio::time::timeout(LIMIT, self.bus.recv())
                .await
                .expect("an incident frame")
                .unwrap();
            if f.event == "incident" {
                return t0(&serde_json::from_str(&f.data).unwrap());
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_satisfied_cause_is_t0s_diagnosis_in_the_incidents_own_frame() {
    let n = Node::new();
    n.shipped("repair-agent-child-exit.md");
    let model = n.agent_api();
    let agent = stub("111-agent");
    let mut r = Rows::agent(n, &agent, Duration::from_secs(3));
    crash(&agent, 0).await;
    // the frame that says it opened says why
    let single = "degraded=false restarting=true not held_degraded => single_exit t0 1000";
    assert_eq!(r.t0_frame().await, format!("1: {single}"));
    assert_eq!(r.n.t0(), (format!("1: {single}"), false));
    assert_eq!(r.n.playbooks_held(), 1);
    // `Degraded` is a change of its own: whichever frame shows it shows the other cause
    for k in 1..5 {
        crash(&agent, k).await;
    }
    let held = "5: degraded=true restarting=false not single_exit => held_degraded t0 1000";
    while r.t0_frame().await != held {}
    r.quiet().await;
    // recovered: the diagnosis stays with the record, the playbook goes
    assert!(agent.restart(GRACE).await);
    assert_eq!(r.t0_frame().await, held, "the close evaluates nothing");
    r.quiet().await;
    assert_eq!(r.n.t0(), (held.to_string(), false));
    assert_eq!(r.n.playbooks_held(), 0, "none held on an idle node");
    let asked = model.accept().map(|(_, from)| from);
    let none = asked.expect_err("no model request: T0 is the evaluator's alone");
    assert_eq!(none.kind(), std::io::ErrorKind::WouldBlock);
    r.stop().await;
    agent.stop_and_wait(GRACE).await;
}

/// §5.1: T0 asks no model: the test above hears none asked. Nor does either half of it name a way
/// to that the agent's own API would not hear: no socket, no HTTP client, no child, no port.
#[test]
fn t0_has_no_way_to_ask_a_model() {
    for file in ["diagnose.rs", "facts.rs"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/daemon/heal");
        let text = std::fs::read_to_string(path.join(file)).unwrap();
        let (code, _) = text.split_once("\n#[cfg(test)]\nmod tests").unwrap();
        assert!(!code.contains("cfg(test)"), "{file}: cut short");
        let code: Vec<&str> = code.lines().filter(|l| !l.starts_with("//")).collect();
        let code = code.join("\n");
        for word in [
            "::net",
            "http",
            "Stream",
            "Command",
            "_PORT",
            "intelligence",
            "interval",
            "sleep",
        ] {
            assert!(!code.contains(word), "{file}: {word}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t0_runs_at_the_open_and_at_a_count_change_and_at_no_other_time() {
    let n = Node::new();
    n.flagged();
    let agent = stub("111-agent");
    let mut r = Rows::agent(n, &agent, LONG);
    crash(&agent, 0).await;
    let plain = "there=false gone=true not flag => plain t0 1000";
    let flag = "there=true gone=false not plain => flag t0 1000";
    assert_eq!(r.t0_frame().await, format!("1: {plain}"));
    // the fact moved; the respawn, heartbeats and a rows change wake the observer
    r.n.flag(true);
    up(&agent, 1).await;
    for _ in 0..3 {
        let beat = serde_json::json!({});
        r.n.api.events.publish("status", &beat);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tick_and_publish(&r.n.api, &r.registry, &fabric(store_open()), "t");
    r.quiet().await;
    assert_eq!(r.n.t0().0, format!("1: {plain}"));
    // read once at the open and held: the file is not asked for again
    let file = "current/share/kb/playbooks/repair-agent-child-exit.md";
    std::fs::remove_file(r.n.dir.path().join(file)).unwrap();
    crash(&agent, 1).await;
    assert_eq!(r.t0_frame().await, format!("2: {flag}"));
    r.n.flag(false);
    r.quiet().await;
    assert_eq!(r.n.t0().0, format!("2: {flag}"));
    assert_eq!(r.n.playbooks_held(), 1);
    r.stop().await;
    agent.stop_and_wait(GRACE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observe_evaluates_nothing_and_the_two_rungs_above_run_t0() {
    let n = Node::new();
    n.flagged();
    // as a restart finds it: the setting is the file's
    let file = n.api.layout.state_dir().join("heal.json");
    std::fs::write(file, r#"{"schema": 1, "heal.autonomy": "observe"}"#).unwrap();
    let agent = stub_after("111-agent", 1);
    let mut r = Rows::agent(n, &agent, LONG);
    crash(&agent, 0).await;
    assert_eq!(r.t0_frame().await, "1:");
    assert_eq!(r.n.t0(), ("1:".to_string(), false), "it reads `open`");
    assert_eq!(r.n.playbooks_held(), 0);
    // a new rung looks at an incident when it next recurs, not when it is set
    r.n.autonomy(Autonomy::Diagnose);
    r.n.api.events.publish("status", &serde_json::json!({}));
    r.quiet().await;
    assert_eq!(r.n.t0().0, "1:");
    let plain = "there=false gone=true not flag => plain t0 1000";
    crash(&agent, 1).await;
    assert_eq!(r.t0_frame().await, format!("2: {plain}"));
    r.n.flag(true);
    r.n.autonomy(Autonomy::Propose);
    crash(&agent, 2).await;
    let flag = "there=true gone=false not plain => flag t0 1000";
    assert_eq!(r.t0_frame().await, format!("3: {flag}"));
    // back at `observe`: what was found stays, nothing more is looked at or held
    r.n.flag(false);
    r.n.autonomy(Autonomy::Observe);
    crash(&agent, 3).await;
    assert_eq!(r.t0_frame().await, format!("4: {flag}"));
    assert_eq!(r.n.playbooks_held(), 0);
    r.stop().await;
    agent.stop_and_wait(GRACE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_playbook_or_a_refused_one_the_incident_is_unable_to_diagnose() {
    let refused = FLAGGED.replace("schema = 1", "schema = 99");
    // one that satisfies both its causes is no diagnosis either, and its checks are recorded
    let both = FLAGGED.replace(r#"when = ["there"]"#, r#"when = ["gone"]"#);
    for (text, want) in [
        (None, "1:"),
        (Some(refused), "1:"),
        (Some(both), "1: there=false gone=true"),
    ] {
        let n = Node::new();
        if let Some(text) = &text {
            n.playbook("repair-agent-child-exit.md", text);
        }
        let agent = stub("111-agent");
        let mut r = Rows::agent(n, &agent, LONG);
        crash(&agent, 0).await;
        assert_eq!(r.t0_frame().await, want);
        assert_eq!(r.n.t0(), (want.to_string(), true));
        // a person's close ends the reading too
        {
            let table = Table::of(&r.n.api);
            let mut table = table.lock();
            let id = table.iter().next().unwrap().id().clone();
            table.close(&id, Closing::Dismissed, Mark::now(1)).unwrap();
        }
        assert_eq!(r.n.t0(), (want.to_string(), false));
        r.stop().await;
        agent.stop_and_wait(GRACE).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_incident_older_than_the_observer_is_diagnosed_at_its_first_read() {
    let n = Node::new();
    n.shipped("repair-111d-unclean-exit.md");
    let fp = Fingerprint::of("111d", "unclean_exit").unwrap();
    let at = Occurrence::once(Mark::now(1));
    Table::of(&n.api).lock().observe(fp, at).unwrap();
    let agent = stub("111-agent");
    let mut r = Rows::agent(n, &agent, LONG);
    let crashed = "1: open=true => crashed t0 1000";
    assert_eq!(r.t0_frame().await, crashed);
    r.n.api.events.publish("status", &serde_json::json!({}));
    r.quiet().await;
    assert_eq!(r.n.t0(), (crashed.to_string(), false));
    r.stop().await;
    agent.stop_and_wait(GRACE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_component_is_served_by_the_any_playbook_and_read_as_its_status_says() {
    let n = Node::new();
    n.shipped("repair-any-child-exit.md");
    let list = ["demo", "other", "absent"].map(component);
    let comps = n.components(list.to_vec());
    let mut bus = n.api.events.subscribe(None).rx;
    let obs = n.observe(LONG);
    for c in &list[..2] {
        comps.enable(&c.id, Some(&c.notice_hash())).await.unwrap();
    }
    comps.disable("other").await.unwrap();
    let demo = {
        let all = comps.controls();
        let (_, c) = all.into_iter().find(|(id, _)| id == "demo").unwrap();
        c.expect("its runner has a child")
    };
    crash(&demo, 0).await;
    let i = loop {
        let f = tokio::time::timeout(LIMIT, bus.recv()).await.unwrap();
        let f = f.unwrap();
        if f.event == "incident" {
            break serde_json::from_str(&f.data).unwrap();
        }
    };
    assert_eq!(t0(&i), "1: open=true => component_exit t0 1000");
    // `component_enabled` reads what `Components::status` does, without its lock
    let facts = {
        let table = Table::of(&n.api);
        let table = table.lock();
        let facts = DaemonFacts::of(&n.api, table.iter().next().unwrap());
        facts
    };
    for (id, want) in [
        ("demo", Some(true)),
        ("other", Some(false)),
        ("absent", None),
    ] {
        assert_eq!(facts.component_enabled(id), want, "{id}");
        let read = match comps.status(id).await.unwrap().state {
            ComponentState::Installed | ComponentState::Running => Some(true),
            ComponentState::Disabled => Some(false),
            ComponentState::Declared | ComponentState::Cached { .. } => None,
        };
        assert_eq!(read, want, "{id}");
    }
    assert_eq!(facts.component_enabled("unheard-of"), None);
    comps.disable("demo").await.unwrap();
    obs.stop().await;
}

/// meshmud and the presence reader are one service: the reader's loop is the incident's, and its
/// playbook reads it (§3.4 rule 3).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_with_two_children_is_read_by_the_one_that_failed() {
    // A background job of a script (a local CI run) is started without Ctrl-C, and its children with
    // it.
    // SAFETY: signal(2) with a default action touches no memory.
    unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    let n = Node::new();
    n.shipped("repair-meshtastic-child-exit.md");
    let (mud, reader) = (stub("meshmud"), stub("meshtastic-presence"));
    Supervised::default()
        .with_children(ServiceId::Meshtastic, vec![mud.control(), reader.control()])
        .publish(&n.api);
    let obs = n.observe(LONG);
    let read = || {
        let table = Table::of(&n.api);
        let table = table.lock();
        let facts = DaemonFacts::of(&n.api, table.iter().next().unwrap());
        let id = ServiceId::Meshtastic;
        (facts.child_state(id), facts.exit_facts(id).unwrap())
    };
    signal(up(&mud, 0).await, libc::SIGINT);
    n.one("meshmud's exit", |i| i.count == 1).await;
    assert_eq!(read().1.signal, Some(libc::SIGINT));
    up(&mud, 1).await;
    for k in 0..5 {
        crash(&reader, k).await;
    }
    n.one("the reader's loop", |i| {
        i.count == 6 && i.severity == Severity::Error
    })
    .await;
    assert_eq!(mud.state(), ChildState::Running);
    let (state, exit) = read();
    assert_eq!(state, Some(ChildState::Degraded));
    assert_eq!((exit.signal, exit.seq), (Some(libc::SIGKILL), 5));
    wait_for("the reader's cause", || {
        n.t0().0.ends_with("=> held_degraded t0 1000").then_some(())
    })
    .await;
    obs.stop().await;
    mud.stop_and_wait(GRACE).await;
    reader.stop_and_wait(GRACE).await;
}
