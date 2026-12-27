//! Layer 9 (`os/9-evolution/README.md` §7.1, §7.4, §7.5; G20): the change engine.
//!
//! Row D19, G20 (1) and (14)'s one-shot half: Layer 6's four device actions behind the engine's
//! `Action` trait against the tape recorded from a real daemon before the move (row P1,
//! `os/9-evolution/verify/tapes/applier-l6/`, `record-applier-tape.sh`). Each case starts from the
//! tape's own files, applies the tape's own proposal through the real applier, spine and decision
//! records in the node-state store, and must leave the files (bytes and mode), the record (read
//! through J9's `get`) and the report the tape holds, `at` and the per-node `rpc_key` normalised as
//! the recorder does. rnsd is a stand-in that lists what `rns/config` holds, with the same edits of
//! its reading that force the tape's failures. The same four through the typed dispatch leave the
//! same files. Then what the tape cannot show: the dispatch refuses a † action in a repair or a fix
//! (§7.2), a plan writes nothing, the cold restore of a run that died, and the node-wide lock.

mod common;

use node111::daemon::devices::applier::{
    Applier, ApplierConfig, ApplierRequest, ApplyProbe, BoxFut, DecisionFile, DeviceLookup,
    OneShotError, OneShots, Refusal, SpineProbe,
};
use node111::daemon::devices::registry::TargetError;
use node111::daemon::heal::action;
use node111::daemon::heal::actions::{implementation, restore_cold, Source};
use node111::daemon::heal::engine::{attempt, Action, Diff, Outcome, Reach};
use node111::daemon::state::service::StateService;
use node111::daemon::transport::posture::{RnsdChild, Spine};
use node111::daemon::transport::rnstatus::{InterfaceFacts, Rnstatus};
use node111::daemon::transport::{config, interfaces};
use node111::daemon::DaemonLayout;
use node111::util::hash::sha256_bytes;
use node111::util::run::{Output, Runner};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TAPES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../9-evolution/verify/tapes/applier-l6"
);

/// The tape's boards: the one an upsert names, and the port of the one `interfaces.toml` drives.
const BOARD: &str = "e1c08a8c036880a9";
fn port_of(board: u8) -> String {
    format!(
        "/dev/serial/by-id/usb-Silicon_Labs_CP2102_USB_to_UART_Bridge_Controller_P1D{board}-if00-port0"
    )
}

/// `state/interfaces.toml` as every case of the tape starts.
fn start_file() -> String {
    format!(
        r#"# P1: board 2 is driven by rnsd (owner = "rnsd"); the region is set so a device upsert renders
schema = 1

[radio]
region = "EU_868"

[[interface]]
name = "P1 board 2"
owner = "rnsd"
type = "RNodeInterface"
port = "{}"
params = {{ frequency = 869525000, bandwidth = 125000, txpower = 14, spreadingfactor = 8, codingrate = 5 }}
"#,
        port_of(2)
    )
}

/// What the recorder makes the daemon read of rnsd (its `rnstatus` wrapper), or does to the file
/// while the probe polls (its region case).
#[derive(Clone, PartialEq)]
enum Reads {
    /// rnsd as it is: no RNode answers, so each one listed is down.
    Plain,
    AllUp,
    NoShared,
    /// It keeps listing this one.
    Keeps(&'static str),
    RegionPutBack,
}

fn reads(case: &str) -> Reads {
    match case {
        "upsert-kept" => Reads::AllUp,
        "posture-probe-failed" => Reads::NoShared,
        "remove-probe-failed" => Reads::Keeps("P1 board 2"),
        "region-probe-failed" => Reads::RegionPutBack,
        _ => Reads::Plain,
    }
}

/// `rnstatus` over an rnsd that runs what `rns/config` says.
struct Rnsd {
    root: PathBuf,
    reads: Reads,
}

impl Runner for Rnsd {
    fn run(&self, _: &str, args: &[&str]) -> anyhow::Result<Output> {
        let mut stdout = String::new();
        if args.len() == 2 {
            if self.reads != Reads::NoShared {
                stdout.push_str(" Shared Instance[rns/111]\n    Status    : Up\n\n");
            }
            let text = std::fs::read_to_string(self.root.join("rns/config"))?;
            let mut listed: Vec<&str> = text
                .lines()
                .zip(text.lines().skip(1))
                .filter(|(_, body)| body.trim() == "type = RNodeInterface")
                .filter_map(|(head, _)| head.trim().strip_prefix("[[")?.strip_suffix("]]"))
                .collect();
            if let Reads::Keeps(name) = self.reads {
                if !listed.contains(&name) {
                    listed.push(name);
                }
            }
            let up = matches!(self.reads, Reads::AllUp | Reads::Keeps(_));
            for name in listed {
                let status = if up { "Up" } else { "Down" };
                stdout.push_str(&format!(
                    " RNodeInterface[{name}]\n    Status    : {status}\n\n"
                ));
            }
        }
        Ok(Output {
            status: 0,
            stdout,
            stderr: String::new(),
        })
    }
    fn run_as(&self, _: &str, program: &str, _: &[&str]) -> anyhow::Result<Output> {
        anyhow::bail!("{program} is not run")
    }
}

/// The rnsd child: always up.
struct Child;

impl RnsdChild for Child {
    fn running(&self) -> bool {
        true
    }
    fn restart(&self, _: Duration) -> BoxFut<'_, bool> {
        Box::pin(async { true })
    }
}

/// The production probe, and the recorder's outside write under it.
struct Probe {
    real: SpineProbe,
    file: PathBuf,
    reads: Reads,
}

impl ApplyProbe for Probe {
    fn interfaces(&self) -> BoxFut<'_, Result<Vec<InterfaceFacts>, String>> {
        self.real.interfaces()
    }
    fn rnsd_running(&self) -> bool {
        self.real.rnsd_running()
    }
    fn helpers_attached(&self) -> BoxFut<'_, bool> {
        self.real.helpers_attached()
    }
    fn file_region(&self) -> BoxFut<'_, Result<Option<String>, String>> {
        if self.reads == Reads::RegionPutBack {
            let text = std::fs::read_to_string(&self.file).unwrap();
            let back = text.replace(r#"region = "US""#, r#"region = "EU_868""#);
            std::fs::write(&self.file, back).unwrap();
        }
        self.real.file_region()
    }
}

struct Boards;

impl DeviceLookup for Boards {
    fn serial_port(&self, id: &str) -> Result<String, TargetError> {
        (id == BOARD)
            .then(|| port_of(1))
            .ok_or(TargetError::NotFound)
    }
}

/// The one-shots' handlers: they answer what the tape's daemon answered, and say what they were
/// asked.
struct Handlers {
    result: Value,
    asked: Arc<Mutex<Vec<String>>>,
}

impl OneShots for Handlers {
    fn identify<'a>(&'a self, id: &'a str) -> BoxFut<'a, Result<Value, OneShotError>> {
        self.asked.lock().unwrap().push(format!("identify {id}"));
        Box::pin(async { Ok(self.result.clone()) })
    }
    fn restart<'a>(&'a self, id: &'a str) -> BoxFut<'a, Result<Value, OneShotError>> {
        self.asked.lock().unwrap().push(format!("restart {id}"));
        Box::pin(async { Ok(self.result.clone()) })
    }
}

fn tape(case: &str) -> Value {
    let text = std::fs::read(Path::new(TAPES).join(format!("{case}.json"))).unwrap();
    serde_json::from_slice(&text).unwrap()
}

/// A node as the tape's cases start: LAN sharing on, no category, the start file, `rns/config`
/// rendered.
struct Node {
    dir: tempfile::TempDir,
    layout: DaemonLayout,
    spine: Arc<Spine>,
    applier: Arc<Applier>,
    state: StateService,
    asked: Arc<Mutex<Vec<String>>>,
}

fn node(reads: Reads, one_shot: Value) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let layout = DaemonLayout {
        root: root.clone(),
        etc: root.join("etc"),
    };
    let st = layout.state_dir();
    std::fs::create_dir_all(&st).unwrap();
    std::fs::create_dir_all(&layout.etc).unwrap();
    std::fs::write(layout.etc.join("env"), "DASHBOARD_LAN=true\n").unwrap();
    std::fs::write(interfaces::path(&st), start_file()).unwrap();
    let spine = spine_at(&layout, reads.clone());
    spine.set_rnsd(Arc::new(Child));
    let probe = Probe {
        real: SpineProbe::new(Arc::clone(&spine), Some(Arc::new(Child)), None),
        file: interfaces::path(&st),
        reads: reads.clone(),
    };
    // a forced failure runs its whole window out, a kept change leaves early
    let kept = matches!(reads, Reads::Plain | Reads::AllUp);
    let state = common::state_service(&root);
    let asked = Arc::<Mutex<Vec<String>>>::default();
    let applier = Applier::new(
        Arc::clone(&spine),
        Arc::new(probe),
        Arc::new(Boards),
        Arc::new(Handlers {
            result: one_shot,
            asked: Arc::clone(&asked),
        }),
        Arc::new(DecisionFile::new(state.clone())),
        ApplierConfig {
            probe_window: Duration::from_millis(if kept { 1_500 } else { 200 }),
            probe_interval: Duration::from_millis(20),
        },
    );
    Node {
        dir,
        layout,
        spine,
        applier,
        state,
        asked,
    }
}

/// The spine as `transport::start` makes it: the file loaded, `rns/config` rendered from it.
fn spine_at(layout: &DaemonLayout, reads: Reads) -> Arc<Spine> {
    let st = layout.state_dir();
    let startup = interfaces::startup(&st, &st.join("devices.json"), &config::config_path(layout));
    let runner = Rnsd {
        root: layout.root.clone(),
        reads,
    };
    let rnstatus = Arc::new(Rnstatus::new(Arc::new(runner), &layout.root));
    let spine = Spine::new(
        layout.clone(),
        startup,
        rnstatus,
        config::lan_sharing(layout),
        config::category_of(layout),
    );
    spine.write_config().unwrap();
    spine
}

/// The two files a device action writes, whole.
type Files = [Vec<u8>; 2];
const WRITTEN: [&str; 2] = ["state/interfaces.toml", "rns/config"];

fn files(layout: &DaemonLayout) -> Files {
    WRITTEN.map(|rel| std::fs::read(layout.root.join(rel)).unwrap())
}

/// The same as a tape's `files` rows: mode and SHA-256, the `rpc_key`'s value normalised.
fn rows(layout: &DaemonLayout) -> Vec<Value> {
    WRITTEN
        .iter()
        .zip(files(layout))
        .map(|(rel, bytes)| {
            let mode = std::fs::metadata(layout.root.join(rel)).unwrap();
            let mode = format!("{:o}", mode.permissions().mode() & 0o777);
            let text = String::from_utf8(bytes).unwrap();
            let text: String = text
                .split_inclusive('\n')
                .map(|l| match l.split_once("rpc_key = ") {
                    Some((indent, _)) => format!("{indent}rpc_key = NORMALISED\n"),
                    None => l.to_string(),
                })
                .collect();
            json!({"path": rel, "mode": mode, "sha256": sha256_bytes(text.as_bytes())})
        })
        .collect()
}

fn taped_rows(tape: &Value) -> Vec<Value> {
    let all = tape["files"].as_array().unwrap();
    let row = |rel: &&str| all.iter().find(|f| f["path"] == **rel).unwrap().clone();
    WRITTEN.iter().map(row).collect()
}

/// Accept the tape's proposal on a fresh node, and hold what it leaves against the tape.
async fn replay(case: &'static str) -> Node {
    let tape = tape(case);
    let n = node(
        reads(case),
        tape["report"]["actions"][0]["result"].to_owned(),
    );
    let id = format!("prop-p1-{case}");
    let req = ApplierRequest::from_body(&id, &tape["proposal"].to_string()).unwrap();
    let report = n.applier.apply(req).await.unwrap();
    assert_eq!(
        serde_json::to_value(&report).unwrap(),
        tape["report"],
        "{case}"
    );
    let mut record = common::decision(&n.state, &id).unwrap();
    record["at"] = "NORMALISED".into();
    assert_eq!(record, tape["decision"], "{case}");
    assert_eq!(rows(&n.layout), taped_rows(&tape), "{case}");
    n
}

const ACTIONS: [&str; 4] = ["upsert", "remove", "posture", "region"];

/// G20 (1): each of the four actions, kept and with its probe failed, leaves what Layer 6 left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_device_actions_leave_what_the_tape_holds() {
    tokio::join!(
        replay("upsert-kept"),
        replay("upsert-probe-failed"),
        replay("remove-kept"),
        replay("remove-probe-failed"),
        replay("posture-kept"),
        replay("posture-probe-failed"),
        replay("region-kept"),
        replay("region-probe-failed"),
    );
}

/// G20 (14): `identify` and a `device` proposal's `service.restart` stay one-shots, as on the tape.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_one_shots_leave_what_the_tape_holds() {
    let (i, r) = tokio::join!(replay("identify"), replay("restart"));
    assert_eq!(*i.asked.lock().unwrap(), [format!("identify {BOARD}")]);
    assert_eq!(*r.asked.lock().unwrap(), ["restart transport"]);
}

/// The action of `tape` as the typed one (row D4), which the dispatch takes.
fn typed(tape: &Value) -> action::Action {
    serde_json::from_value(tape["proposal"]["actions"][0].clone()).unwrap()
}

/// The typed action's implementation on `n`, planned: nothing is written, the same facts give the
/// same plan, and it is one that cannot cut the node off.
fn planned(n: &Node, action: &action::Action) -> (Box<dyn Action>, Diff, bool) {
    let hosts = n.applier.hosts();
    // a † action is a `device` proposal's only
    let source = match action.playbook_may_carry() {
        true => Source::Repair,
        false => Source::Device,
    };
    let mut a = implementation(action, source, &hosts).unwrap();
    assert_eq!(a.name(), action.name());
    let before = files(&n.layout);
    let plan = a.plan(&hosts.device.facts());
    assert_eq!(plan, a.plan(&hosts.device.facts()));
    assert_eq!(files(&n.layout), before, "a plan writes nothing");
    assert_eq!(
        (&plan.preflight, plan.reach, plan.evicts),
        (&Ok(()), Reach::None, 0)
    );
    (a, plan.diff, plan.removes_capability)
}

/// The same four as typed actions, the posture and the region as a repair's: the dispatch leaves the
/// tape's files, and what the plan said is what the apply left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_typed_action_is_dispatched_to_the_same_implementation() {
    for name in ACTIONS {
        for kept in [true, false] {
            let case = format!("{name}-{}", if kept { "kept" } else { "probe-failed" });
            let tape = tape(&case);
            let n = node(reads(&case), Value::Null);
            let (mut a, diff, removes) = planned(&n, &typed(&tape));
            assert_eq!(removes, name == "remove", "{case}");
            let Diff::Interfaces { before, after } = diff else {
                panic!("{case}: no diff")
            };
            assert_eq!(*before, n.spine.file());
            let outcome = attempt(&mut *a).await;
            if kept {
                assert_eq!(outcome, Outcome::Kept, "{case}");
                assert_eq!(*after, n.spine.file(), "{case}");
            } else {
                let Outcome::Reverted { why, note: None } = outcome else {
                    panic!("{case}: {outcome:?}")
                };
                let reason = format!("probe_failed: {why} (reverted)");
                assert_eq!(tape["report"]["reason"], reason, "{case}");
                assert_eq!(*before, n.spine.file(), "{case}");
            }
            assert_eq!(rows(&n.layout), taped_rows(&tape), "{case}");
        }
    }
}

/// An action with no arm is refused, and so is one its plan refuses; turning a switch of the posture
/// off removes a capability, turning it on does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_dispatch_and_the_plan_refuse_before_any_write() {
    let n = node(Reads::Plain, Value::Null);
    let hosts = n.applier.hosts();
    let before = files(&n.layout);
    let parse = |v: Value| serde_json::from_value::<action::Action>(v).unwrap();
    for v in [
        json!({"action": "identify", "device_id": BOARD}),
        json!({"action": "service.restart", "service_id": "transport"}),
        json!({"action": "settings.set", "key": "fabric.listen_lan", "value": true}),
        json!({"action": "component.disable", "id": "lxmf"}),
        json!({"action": "bridge.edge.pause", "edge_id": "be-1"}),
        json!({"action": "advise", "text": "Move the antenna."}),
    ] {
        let a = parse(v);
        let Err(Refusal::Unsupported(name)) = implementation(&a, Source::Device, &hosts) else {
            panic!("{} has an implementation", a.name())
        };
        assert_eq!(name, a.name());
    }
    let unknown = json!({"action": "rns.interface.remove", "name": "Nope"});
    let mut a = implementation(&parse(unknown), Source::Device, &hosts).unwrap();
    let plan = a.plan(&hosts.device.facts());
    assert!(matches!(plan.preflight, Err(Refusal::NotFound(_))));
    assert_eq!(plan.diff, Diff::Nothing);
    // and an apply without a plan does nothing
    assert!(matches!(attempt(&mut *a).await, Outcome::NotApplied(_)));
    assert_eq!(files(&n.layout), before);
    // sharing is on and transport off on this node
    for (posture, removes) in [
        (json!({"share_instance": false}), true),
        (json!({"share_instance": true}), false),
        (json!({"enable_transport": true}), false),
        (json!({"enable_transport": false}), false),
    ] {
        let mut v = posture.clone();
        v["action"] = "rns.posture.set".into();
        assert_eq!(planned(&n, &parse(v)).2, removes, "{posture}");
    }
}

/// §7.2 †: a repair or a fix never gets the implementation of an action that is a human's or a
/// `device` proposal's, whoever read its body; the two it may carry are the same from both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repair_or_a_fix_never_makes_a_human_only_change() {
    let n = node(Reads::Plain, Value::Null);
    let hosts = n.applier.hosts();
    let made = |a: &action::Action, source| implementation(a, source, &hosts).map(|i| i.name());
    for name in ACTIONS {
        let a = typed(&tape(&format!("{name}-kept")));
        assert_eq!(made(&a, Source::Device), Ok(a.name()));
        let repair = match name {
            "posture" | "region" => Ok(a.name()),
            _ => Err(Refusal::NotInRepair(a.name().into())),
        };
        assert_eq!(made(&a, Source::Repair), repair);
    }
    for v in [
        json!({"action": "identify", "device_id": BOARD}),
        json!({"action": "bridge.edge.pause", "edge_id": "be-1"}),
        json!({"action": "bridge.edge.set", "edge_id": "be-1", "oversize": "split"}),
        json!({"action": "bridge.order.set", "order": ["reticulum"]}),
    ] {
        let a: action::Action = serde_json::from_value(v).unwrap();
        let why = made(&a, Source::Repair).unwrap_err();
        assert_eq!(why, Refusal::NotInRepair(a.name().into()));
        assert_eq!(why.problem().problem.code, "unsupported_action");
    }
}

/// `n` as a run that died with `case` applied and nothing kept leaves it: its files, and the snapshot
/// taken before.
async fn died_mid_apply(case: &str) -> (Node, &'static str, Vec<u8>, Files) {
    let n = node(reads(case), Value::Null);
    let before = files(&n.layout);
    let (mut a, ..) = planned(&n, &typed(&tape(case)));
    let snapshot = a.snapshot().await;
    a.apply().await.unwrap();
    assert_ne!(files(&n.layout)[0], before[0], "{case} applied");
    let name = a.name();
    (n, name, snapshot, before)
}

/// §7.5: at a start with no child and no store, the cold restore of each action puts both files back
/// byte for byte, whatever of it an earlier try had done, and the transport starts on them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_restore_puts_the_files_back_and_can_run_twice() {
    for name in ACTIONS {
        let (n, action, snapshot, before) = died_mid_apply(&format!("{name}-kept")).await;
        let after = files(&n.layout);
        let key = String::from_utf8_lossy(&before[1]).into_owned();
        let key = key.split_once("rpc_key = ").unwrap().1;
        let key = key.lines().next().unwrap();
        assert!(
            !String::from_utf8_lossy(&snapshot).contains(key),
            "a snapshot holds no secret"
        );
        // whole, then again, then after a try cut between its two writes
        for half in [false, false, true] {
            if half {
                for (rel, bytes) in WRITTEN.iter().zip([&before[0], &after[1]]) {
                    std::fs::write(n.layout.root.join(rel), bytes).unwrap();
                }
            }
            assert_eq!(restore_cold(&n.layout, action, &snapshot), Ok(None));
            assert_eq!(files(&n.layout), before, "{action}");
            for rel in WRITTEN {
                let mode = std::fs::metadata(n.layout.root.join(rel)).unwrap();
                assert_eq!(mode.permissions().mode() & 0o777, 0o600, "{rel}");
            }
        }
        let names = std::fs::read_dir(n.layout.state_dir()).unwrap();
        let mut names = names.map(|e| e.unwrap().file_name().into_string().unwrap());
        assert!(!names.any(|f| f.contains(".tmp-")), "no half file is left");
        let spine = spine_at(&n.layout, Reads::Plain);
        assert_eq!(files(&n.layout), before, "the start changes nothing");
        assert!(spine.file().interface("P1 board 2").is_some());
    }
}

/// What a cold restore reads and finds is not trusted: a snapshot that is cut, long or not one, an
/// action that has none and a newer release's file each leave the files alone; a link is replaced,
/// never written through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_restore_refuses_what_it_cannot_read() {
    let (n, action, snapshot, before) = died_mid_apply("region-kept").await;
    let after = files(&n.layout);
    let mut long = snapshot.clone();
    long.push(0);
    let huge = [1u8, 1, 0xff, 0xff, 0xff, 0xff, b'x'].to_vec();
    let cut = (0..snapshot.len()).map(|n| snapshot[..n].to_vec());
    for bad in cut.chain([long, huge, b"{}".to_vec(), vec![1, 0, 0, 0]]) {
        assert!(restore_cold(&n.layout, action, &bad).is_err());
    }
    for unknown in ["service.restart", "identify", "firmware.flash", ""] {
        assert!(restore_cold(&n.layout, unknown, &snapshot).is_err());
    }
    assert_eq!(files(&n.layout), after);

    let file = n.layout.root.join(WRITTEN[0]);
    std::fs::write(&file, "schema = 2\nnew = true\n").unwrap();
    assert!(restore_cold(&n.layout, action, &snapshot).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"schema = 2\nnew = true\n");

    let outside = n.dir.path().join("outside");
    std::fs::write(&outside, "not ours").unwrap();
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&outside, &file).unwrap();
    assert_eq!(restore_cold(&n.layout, action, &snapshot), Ok(None));
    assert_eq!(std::fs::read(&outside).unwrap(), b"not ours");
    assert!(std::fs::symlink_metadata(&file).unwrap().is_file());
    assert_eq!(files(&n.layout), before);
}

/// A file the daemon could not load again (another hand broke it under a running daemon) is not put
/// back over the one it held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_restore_never_leaves_a_file_that_does_not_load() {
    let n = node(Reads::Plain, Value::Null);
    let file = n.layout.root.join(WRITTEN[0]);
    std::fs::write(&file, "[radio\n").unwrap();
    let (a, ..) = planned(&n, &typed(&tape("region-kept")));
    let snapshot = a.snapshot().await;
    restore_cold(&n.layout, a.name(), &snapshot).unwrap();
    assert_eq!(interfaces::read(&file).unwrap(), n.spine.file());
}

/// §7.4: the applier's one lock is the engine's. While another apply of the node holds it, a proposal
/// writes nothing, not even its pending record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_apply_at_a_time_on_a_node() {
    let n = node(Reads::Plain, Value::Null);
    let before = files(&n.layout);
    let lock = n.applier.node_lock();
    let held = lock.hold().await;
    let body = tape("region-kept")["proposal"].to_string();
    let req = ApplierRequest::from_body("prop-wait", &body).unwrap();
    let applier = Arc::clone(&n.applier);
    let waiting = tokio::spawn(async move { applier.apply(req).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());
    assert_eq!(files(&n.layout), before);
    assert_eq!(common::decision(&n.state, "prop-wait"), None);
    drop(held);
    assert!(waiting.await.unwrap().unwrap().applied);
}
