//! T5 acceptance: Linux installer state machine end-to-end against a fixture
//! HTTP server + scripted MockRunner + temp fs roots — happy path + idempotent
//! re-run, downgrade refusal, degraded container path, clock-skew refusal, and
//! the stage step's Layer 5 cross-check (fresh extraction and the "already
//! staged" content probe; os/5-messaging/README.md §19 L1). Then the presence
//! venv (os/5-messaging/README.md §14) with a fake python3/pip
//! (`fake_python`): a fresh install builds it from the pinned lock before step 7
//! hands `venvs/` to node111, a re-run leaves it alone, and a failed build
//! never fails the install (a receipt degrade branch). And the rns closure on
//! a fresh Debian whose `python3` has no pip module: a throwaway venv's own
//! pip downloads it (`packages::pip_closure`).
//!
//! The optional components (Layer 6 §2.1 rule 3): every run hands step 5 the
//! embedded declarations through `run_with_components` minus any binary that
//! would be pre-downloaded (its pin names a real host, and the harness's
//! fetcher is real), so no test reaches the network; the Delta Chat core and
//! Madmail stay in (`[install] prefetch = false`: never downloaded, and the
//! happy path proves it through the production `run_with`).

mod common;
mod fake_python;

use node111::calver::Calver;
use node111::daemon::components::manifest::{self, Component, Payload};
use node111::daemon::transport::venv::presence::{self, Outcome, PresenceVenvError};
use node111::daemon::DaemonLayout;
use node111::install::context::InstallContext;
use node111::install::receipt::Receipt;
use node111::install::{run_with, run_with_components, supervise};
use node111::manifest::layer5;
use node111::testkit::{MapEnv, MockRunner};
use node111::util::run::{Output, Runner};
use std::path::Path;
use std::time::Duration;

/// The embedded component declarations minus every binary payload step 5
/// would download (module doc).
fn harness_components() -> Vec<Component> {
    let all = manifest::load_embedded();
    let kept: Vec<Component> = all
        .into_iter()
        .filter(|c| !(c.prefetch && matches!(c.payload, Payload::Binary { .. })))
        .collect();
    for id in ["deltachat", "madmail", "lxmf"] {
        assert!(kept.iter().any(|c| c.id == id), "{id} stays in the harness");
    }
    kept
}

fn out(status: i32, stdout: &str) -> Output {
    Output {
        status,
        stdout: stdout.to_string(),
        stderr: String::new(),
    }
}

const RELEASE: &str = "2026.10.12";

/// Build a served dir: signed manifest (`extra` sections appended after the
/// keychain) + `payload` + rns-lock + health + 204.
fn served_dir_with(release: &str, payload: Vec<u8>, extra: &str) -> (tempfile::TempDir, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let rns_lock = b"rns==1.5.6 --hash=sha256:abcdef\n".to_vec();
    std::fs::write(dir.path().join("rns-lock.txt"), &rns_lock).unwrap();
    std::fs::write(
        dir.path().join("health"),
        r#"{"schema":1,"status":"ok","components":{"identity":true,"kb":true,"transport":"absent","updater_idle":true}}"#,
    )
    .unwrap();
    let manifest = format!(
        r#"manifest-version = 1
date = "{release}"
channel = "stable"
release = "{release}"
min-upgrade-from = "2026.10.01"

[pkg.111.target.x86_64-unknown-linux-musl]
url = "https://example.invalid/111"
sha256 = "{a64}"
size = 100

[payload.x86_64-unknown-linux-musl]
url = "PAYLOAD_URL"
sha256 = "{psha}"
size = {plen}

[rns-lock]
url = "RNS_URL"
sha256 = "{rsha}"
size = {rlen}

[kb]
url = "https://example.invalid/kb.tar.gz"
sha256 = "{a64}"
size = 100

[[keychain]]
generation = 0
pubkey = "RWRoot00000000000000000000000000000000000000000="

[[keychain]]
generation = 1
pubkey = "RWGen100000000000000000000000000000000000000000="
signature_by_previous = "untrusted comment: fixture\\nplaceholder"
{extra}"#,
        a64 = "a".repeat(64),
        psha = node111::util::hash::sha256_bytes(&payload),
        plen = payload.len(),
        rsha = node111::util::hash::sha256_bytes(&rns_lock),
        rlen = rns_lock.len()
    );
    std::fs::write(dir.path().join("payload.tar.gz"), &payload).unwrap();
    std::fs::write(dir.path().join("channel-111-stable.toml"), &manifest).unwrap();
    (dir, payload)
}

fn sign_served(dir: &Path, port: u16) {
    let p = dir.join("channel-111-stable.toml");
    let m = std::fs::read_to_string(&p)
        .unwrap()
        .replace(
            "PAYLOAD_URL",
            &format!("http://127.0.0.1:{port}/payload.tar.gz"),
        )
        .replace("RNS_URL", &format!("http://127.0.0.1:{port}/rns-lock.txt"));
    std::fs::write(&p, m).unwrap();
    common::sign_file(&common::minisign_fixture_key(), &p);
}

fn base_env(distro: &str) -> MapEnv {
    MapEnv::new()
        .dir("/run/systemd/system", &["control"])
        .file("/proc/1/comm", "systemd\n")
        .file(
            "/proc/net/route",
            "Iface\tDestination\tGateway\neth0\t00000000\t0101A8C0\n",
        )
        .cmd("uname -m", "x86_64\n")
        .file(
            "/proc/cpuinfo",
            "processor\t: 0\nprocessor\t: 1\nprocessor\t: 2\nprocessor\t: 3\n",
        )
        .file("/proc/meminfo", "MemTotal:        8167848 kB\n")
        .file("/etc/os-release", &format!("ID={distro}\n"))
        .cmd("systemd-detect-virt --container", "none\n")
        .file("/proc/version", "Linux version 6.1.0\n")
        .dir("/sys/class/power_supply", &["AC"])
        .dir("/sys/class/net", &["lo"])
        .dir("/sys/class/bluetooth", &[])
        .dir("/sys/bus/usb/devices", &[])
        .dir("/sys/bus/pci/devices", &[])
}

struct Flow {
    _served: tempfile::TempDir,
    _node: tempfile::TempDir,
    fs_root: tempfile::TempDir,
    port: u16,
    layout: DaemonLayout,
}

fn setup(date_header: Option<String>) -> Flow {
    setup_with(date_header, common::build_payload(), "")
}

/// [`setup`] serving `payload` with `extra` manifest sections.
fn setup_with(date_header: Option<String>, payload: Vec<u8>, extra: &str) -> Flow {
    let (served, _) = served_dir_with(RELEASE, payload, extra);
    let port = common::serve_dir(served.path().to_path_buf(), date_header);
    sign_served(served.path(), port);
    let node = tempfile::tempdir().unwrap();
    let fs_root = tempfile::tempdir().unwrap();
    let layout = DaemonLayout {
        root: node.path().join("var/lib/111"),
        etc: fs_root.path().join("etc/111"),
    };
    std::fs::create_dir_all(&layout.root).unwrap();
    Flow {
        _served: served,
        _node: node,
        fs_root,
        port,
        layout,
    }
}

/// The full MockRunner script for one install pass (paths from the layout).
fn script(
    layout: &DaemonLayout,
    user_exists: bool,
    hostname_only_loopback: bool,
) -> Vec<(String, Output)> {
    let root = layout.root.to_string_lossy().into_owned();
    let cache = format!("{root}/cache/packages");
    let lock = format!("{cache}/python/rns-lock.txt");
    let tool = format!("{root}/{}", node111::install::packages::RNS_PIP_VENV);
    let ctool = format!("{root}/{}", node111::install::packages::COMPONENTS_PIP_VENV);
    let mut s: Vec<(String, Output)> = vec![
        ("apt-get update".into(), out(0, "")),
        ("apt-get install -y python3 python3-venv iw ca-certificates".into(), out(0, "")),
        (
            format!("apt-get install -y --download-only --reinstall -o Dir::Cache::archives={cache} python3 python3-venv iw ca-certificates"),
            out(0, ""),
        ),
        (format!("python3 -m venv {tool}"), out(0, "")),
        (
            format!("{tool}/bin/pip download --require-hashes -r {lock} -d {cache}/python"),
            out(0, ""),
        ),
        // Layer 6 §2.1 rule 3: the optional components' closures (the lxmf lock is
        // embedded beside assets/components/lxmf.toml) through a throwaway venv's pip
        (format!("python3 -m venv {ctool}"), out(0, "")),
        (
            format!("{ctool}/bin/pip download --require-hashes -r {ctool}/lxmf-lock.txt -d {cache}/lxmf"),
            out(0, ""),
        ),
    ];
    if !user_exists {
        s.push(("id node111".into(), out(1, "")));
        s.push((
            "useradd --system --home-dir /var/lib/111 --shell /usr/sbin/nologin node111".into(),
            out(0, ""),
        ));
    } else {
        s.push(("id node111".into(), out(0, "")));
    }
    s.extend([
        ("getent group dialout".into(), out(0, "dialout:x:20:\n")),
        ("getent group uucp".into(), out(2, "")), // absent → stripped from unit
        ("usermod -aG dialout node111".into(), out(0, "")),
    ]);
    s.push(("systemctl daemon-reload".into(), out(0, "")));
    if !user_exists {
        // a first run: the journal namespace's configuration is new
        let restart = "systemctl try-restart systemd-journald@111node.service";
        s.push((restart.into(), out(0, "")));
    }
    s.extend([
        ("udevadm control --reload".into(), out(0, "")),
        ("udevadm trigger".into(), out(0, "")),
    ]);
    let start = "systemctl enable --now 111node.service 111node-update.path";
    s.push((start.into(), out(0, "")));
    if !user_exists {
        s = restarting(s);
    }
    if hostname_only_loopback {
        s.push(("hostname -I".into(), out(0, "127.0.0.1\n")));
    }
    s
}

/// `script` for a run that changes what the daemon starts from: it is restarted.
fn restarting(mut script: Vec<(String, Output)>) -> Vec<(String, Output)> {
    let start = script.iter().position(|(c, _)| c.contains("enable --now"));
    let calls = [
        "systemctl enable 111node.service 111node-update.path",
        "systemctl restart 111node-update.path 111node.service",
    ];
    let start = start.unwrap();
    script.splice(start..=start, calls.map(|c| (c.into(), out(0, ""))));
    script
}

fn ctx_for<'a>(
    flow: &'a Flow,
    runner: &'a dyn Runner,
    env: &'a MapEnv,
    allow_degraded: bool,
) -> InstallContext<'a> {
    InstallContext {
        layout: flow.layout.clone(),
        fs_root: flow.fs_root.path().to_path_buf(),
        runner,
        env,
        allow_degraded,
        min_installer_version: "2026.10.01".parse::<Calver>().unwrap(),
        manifest_base: format!("http://127.0.0.1:{}", flow.port),
        manifest_fallback: None,
        health_base: format!("http://127.0.0.1:{}", flow.port),
        probe_204: vec![format!("http://127.0.0.1:{}/204", flow.port)],
        node_ids: || None,
        check_root: false,
    }
}

#[test]
fn happy_path_end_to_end_and_idempotent_rerun() {
    let flow = setup(None);
    let env = base_env("debian");

    // --- first run ---
    let runner = MockRunner::new(script(&flow.layout, false, true));
    let ctx = ctx_for(&flow, &runner, &env, false);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    // the production entry (the embedded declarations): safe offline only
    // because no embedded binary is pre-downloaded
    assert!(
        manifest::load_embedded()
            .iter()
            .all(|c| !(c.prefetch && matches!(c.payload, Payload::Binary { .. }))),
        "an embedded binary payload would be pre-downloaded"
    );
    let receipt = run_with(&ctx, &fetcher)
        .unwrap_or_else(|e| panic!("install failed: {e:#}\ncalls: {:?}", runner.calls()));
    // the Raspberry Pi floor: the ~104 MB Delta Chat + Madmail payloads are not
    // pre-downloaded and get no notice until `111 install --components` runs
    for id in ["deltachat", "madmail", "simplex"] {
        let c = manifest::load_embedded()
            .into_iter()
            .find(|c| c.id == id)
            .unwrap();
        assert!(
            !flow.layout.root.join("cache/packages").join(id).exists(),
            "{id} not cached"
        );
        assert!(
            !receipt.notices.iter().any(|n| n.hash == c.notice_hash()),
            "{id}: no notice"
        );
        assert!(!receipt
            .cache_hashes
            .keys()
            .any(|k| k.starts_with(&format!("packages/{id}/"))));
    }

    assert_eq!(receipt.version, RELEASE);
    assert_eq!(receipt.category, "Node2A");
    assert!(receipt.gateway);
    // L1 v2.2: the receipt carries the NodeId as the §7 machine string (hex).
    let node_id = node111::identity::parse_node_id_hex(&receipt.node_id)
        .unwrap_or_else(|| panic!("receipt.node_id is not 64 hex: {:?}", receipt.node_id));
    assert!(receipt
        .cache_hashes
        .contains_key("packages/python/rns-lock.txt"));

    // side effects
    let root = &flow.layout.root;
    assert!(root.join("releases/2026.10.12/bin/111").exists());
    assert_eq!(
        std::fs::read_link(root.join("current"))
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy(),
        RELEASE
    );
    assert!(root.join("state/floor.json").exists());
    assert!(root.join("receipt.json").exists());
    assert!(root.join("state/offer.json").exists());
    assert!(flow.fs_root.path().join("usr/local/bin/111").exists());
    assert!(flow
        .fs_root
        .path()
        .join("usr/local/bin/111-uninstall")
        .exists());
    let unit = std::fs::read_to_string(
        flow.fs_root
            .path()
            .join("etc/systemd/system/111node.service"),
    )
    .unwrap();
    assert!(
        unit.contains("SupplementaryGroups=dialout"),
        "groups present: {unit}"
    );
    assert!(
        !unit
            .lines()
            .any(|l| l.starts_with("SupplementaryGroups=") && l.contains("uucp")),
        "absent group stripped from directive: {unit}"
    );
    assert!(flow
        .fs_root
        .path()
        .join("etc/systemd/system/111node-update.path")
        .exists());
    assert!(flow
        .fs_root
        .path()
        .join("etc/udev/rules.d/99-111-lora.rules")
        .exists());
    // lab finding 6: the 100M cap where systemd reads it (journald.conf(5): journald@NAMESPACE.conf)
    let etc_systemd = flow.fs_root.path().join("etc/systemd");
    let cap = std::fs::read_to_string(etc_systemd.join("journald@111node.conf")).unwrap();
    assert!(cap.lines().any(|l| l == "SystemMaxUse=100M"), "{cap}");
    let old = etc_systemd.join("journald.111node.conf");
    assert!(!old.exists());
    // L2 §13 identity file set with perms (written by id111's atomic writer)
    use std::os::unix::fs::PermissionsExt;
    let id_dir = root.join("identity");
    let mode = |name: &str| id_dir.join(name).metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(
        id_dir.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(mode("mnemonic"), 0o600);
    assert_eq!(mode("keyset"), 0o600);
    assert_eq!(mode("nodeid"), 0o644);
    assert_eq!(mode("descriptor"), 0o644);
    assert_eq!(mode("counters"), 0o600);
    // the nodeid record is `0xed 0x01 ‖ NodeId` and agrees with the receipt
    let record = std::fs::read(id_dir.join("nodeid")).unwrap();
    assert_eq!(&record[..2], &[0xed, 0x01]);
    assert_eq!(&record[2..], node_id.as_bytes());
    // no provisional-seam files, and the dir round-trips through the binding
    assert_eq!(
        std::fs::read_dir(&id_dir).unwrap().count(),
        5,
        "exactly the five §13 files"
    );
    assert_eq!(
        node111::identity::load(&id_dir).unwrap().node_id_hex(),
        receipt.node_id
    );
    runner.assert_exhausted();

    // a former installer's file, at the name systemd does not read
    std::fs::write(&old, cap).unwrap();

    // --- idempotent re-run (same release): all steps probe, nothing breaks ---
    let runner2 = MockRunner::new(script(&flow.layout, true, true));
    let ctx2 = ctx_for(&flow, &runner2, &env, false);
    let receipt2 = run_with_components(&ctx2, &fetcher, &harness_components())
        .unwrap_or_else(|e| panic!("re-run failed: {e:#}\ncalls: {:?}", runner2.calls()));
    assert_eq!(receipt2.version, RELEASE);
    // identity NOT regenerated
    assert_eq!(receipt2.node_id, receipt.node_id);
    assert_eq!(
        std::fs::read(root.join("identity/nodeid")).unwrap(),
        record,
        "nodeid record unchanged by the re-run"
    );
    // offer not re-written
    let offer: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("state/offer.json")).unwrap())
            .unwrap();
    assert_eq!(offer["state"], "offered");
    runner2.assert_exhausted();
    assert!(!old.exists(), "ours at the old name is removed");

    // an operator's own file at that name stays
    std::fs::write(&old, "[Journal]\nCompress=no\n").unwrap();
    let runner3 = MockRunner::new(supervise_script(&flow.layout, true));
    supervise::run(&ctx_for(&flow, &runner3, &env, false), false, false).unwrap();
    assert!(old.exists());
}

#[test]
fn downgrade_refused() {
    let flow = setup(None);
    let env = base_env("debian");
    // prior receipt claims a NEWER version than the manifest offers
    let r = Receipt::new("2026.11.01");
    r.write(&flow.layout.root.join("receipt.json")).unwrap();

    let runner = MockRunner::new(Vec::<(String, Output)>::new());
    let ctx = ctx_for(&flow, &runner, &env, false);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let err = run_with_components(&ctx, &fetcher, &harness_components()).unwrap_err();
    assert!(err.to_string().contains("downgrade"), "{err}");
}

#[test]
fn degraded_container_gets_dropin() {
    let flow = setup(None);
    let env = base_env("debian").cmd("systemd-detect-virt --container", "docker\n");
    let runner = MockRunner::new(script(&flow.layout, false, true));
    let ctx = ctx_for(&flow, &runner, &env, true); // --allow-degraded
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let receipt = run_with_components(&ctx, &fetcher, &harness_components())
        .unwrap_or_else(|e| panic!("degraded install failed: {e:#}"));
    assert!(receipt.degrade_branches.is_empty() || receipt.degrade_branches.len() <= 1);
    assert!(flow
        .fs_root
        .path()
        .join("etc/systemd/system/111node.service.d/10-container.conf")
        .exists());
}

#[test]
fn clock_skew_refuses() {
    let flow = setup(Some("Wed, 01 Jan 2020 00:00:00 GMT".into()));
    let env = base_env("debian");
    let runner = MockRunner::new(Vec::<(String, Output)>::new());
    let ctx = ctx_for(&flow, &runner, &env, false);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let err = run_with_components(&ctx, &fetcher, &harness_components()).unwrap_err();
    assert!(err.to_string().contains("clock"), "{err}");
}

/// F1: installer killed mid-extract leaves a torn .tmp dir — re-run must heal
/// (content probe, never existence: the torn dir is removed and restaged).
#[test]
fn f1_torn_stage_heals() {
    let flow = setup(None);
    let env = base_env("debian");
    // simulate the kill-mid-extract debris
    let debris = flow.layout.root.join("releases/.2026.10.12.tmp-9999");
    std::fs::create_dir_all(&debris).unwrap();
    std::fs::write(debris.join("partial"), b"torn").unwrap();
    // and a torn RELEASE dir (rename happened, tree incomplete)
    let torn = flow.layout.root.join("releases/2026.10.12");
    std::fs::create_dir_all(&torn).unwrap();
    std::fs::write(torn.join("bin"), b"incomplete").unwrap();

    let runner = MockRunner::new(script(&flow.layout, false, true));
    let ctx = ctx_for(&flow, &runner, &env, false);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let receipt = run_with_components(&ctx, &fetcher, &harness_components())
        .unwrap_or_else(|e| panic!("heal install failed: {e:#}"));
    assert_eq!(receipt.version, RELEASE);
    // debris gone, real tree verified
    assert!(!flow
        .layout
        .root
        .join("releases/.2026.10.12.tmp-9999")
        .exists());
    let release = flow.layout.root.join("releases/2026.10.12");
    assert!(release.join("bin/111").exists());
    assert!(node111::daemon::updater::stage::verify_tree(&release).is_ok());
    runner.assert_exhausted();
}

#[test]
fn supervise_unit_rendering_is_embedded() {
    // The embedded unit carries the supervision contract (spot-check the spec anchors).
    let _ = supervise::run; // module compiles with embedded assets
    let unit = include_str!("../../../systemd/111node.service");
    for anchor in [
        "Type=notify",
        "WatchdogSec=30",
        "StartLimitIntervalSec=0",
        "ExecStartPre=+/usr/local/bin/111 update-guard",
        "LogNamespace=111node",
        "ProtectSystem=strict",
        "ReadWritePaths=/var/lib/111",
    ] {
        assert!(unit.contains(anchor), "unit missing {anchor}");
    }
}

/// The part of [`script`] step 7 runs, without the health check after it.
fn supervise_script(layout: &DaemonLayout, again: bool) -> Vec<(String, Output)> {
    let all = script(layout, again, false);
    let step7 = all.iter().position(|(c, _)| c == "id node111").unwrap();
    all.into_iter().skip(step7).collect()
}

/// Lab finding 3: `StateDirectory=` in the update unit gave the tree to root and locked the daemon
/// out, in the daemon's unit it gave root's part to node111 (finding 1). Of what the installer writes,
/// no unit re-owns anything and both write exactly the node root.
#[test]
fn no_installed_unit_re_owns_the_tree() {
    let flow = setup(None);
    let env = base_env("debian");
    let runner = MockRunner::new(supervise_script(&flow.layout, false));
    let ctx = ctx_for(&flow, &runner, &env, false);
    std::fs::create_dir_all(flow.layout.state_dir()).unwrap();
    supervise::run(&ctx, true, false).unwrap();
    runner.assert_exhausted();
    let system = flow.fs_root.path().join("etc/systemd/system");
    let read = |name: &str| std::fs::read_to_string(system.join(name)).unwrap();
    let values = |text: &str, key: &str| -> Vec<String> {
        text.lines()
            .filter_map(|l| {
                l.trim()
                    .strip_prefix(key)?
                    .strip_prefix('=')
                    .map(String::from)
            })
            .collect()
    };
    for name in ["111node.service", "111node-update.service"] {
        let unit = read(name);
        assert_eq!(values(&unit, "ReadWritePaths"), ["/var/lib/111"], "{name}");
        assert_eq!(values(&unit, "ProtectSystem"), ["strict"], "{name}");
    }
    let mut seen = 0;
    for dir in [system.clone(), system.join("111node.service.d")] {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                continue;
            }
            seen += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            for owned in ["State", "Cache", "Logs", "Configuration"] {
                let key = format!("{owned}Directory");
                assert!(
                    values(&text, &key).is_empty(),
                    "{key} in {}",
                    path.display()
                );
            }
        }
    }
    assert_eq!(seen, 4, "two services, the path unit, the drop-in");
}

const MESHMUD: &[u8] = b"meshmud v1.0.0 linux/amd64 static";

/// Serve `payload` and return a parsed manifest pinning it (plus `extra`
/// sections) — the stage step takes an already-verified manifest.
fn stage_fixture(
    payload: &[u8],
    extra: &str,
) -> (tempfile::TempDir, node111::manifest::ChannelManifest) {
    let served = tempfile::tempdir().unwrap();
    std::fs::write(served.path().join("payload.tar.gz"), payload).unwrap();
    let port = common::serve_dir(served.path().to_path_buf(), None);
    let text = format!(
        r#"manifest-version = 1
date = "{RELEASE}"
channel = "stable"
release = "{RELEASE}"
min-upgrade-from = "2026.10.01"

[pkg.111.target.x86_64-unknown-linux-musl]
url = "https://example.invalid/111"
sha256 = "{a64}"
size = 100

[payload.x86_64-unknown-linux-musl]
url = "http://127.0.0.1:{port}/payload.tar.gz"
sha256 = "{psha}"
size = {plen}

[rns-lock]
url = "https://example.invalid/rns-lock.txt"
sha256 = "{a64}"
size = 100

[kb]
url = "https://example.invalid/kb.tar.gz"
sha256 = "{a64}"
size = 100

[[keychain]]
generation = 0
pubkey = "RWRoot00000000000000000000000000000000000000000="
{extra}"#,
        a64 = "a".repeat(64),
        psha = node111::util::hash::sha256_bytes(payload),
        plen = payload.len(),
    );
    let manifest = node111::manifest::ChannelManifest::parse(&text).unwrap();
    (served, manifest)
}

/// A context for the stage step alone (it runs no commands and probes nothing).
fn stage_ctx<'a>(
    layout: &DaemonLayout,
    fs_root: &Path,
    runner: &'a dyn Runner,
    env: &'a MapEnv,
) -> InstallContext<'a> {
    InstallContext {
        layout: layout.clone(),
        fs_root: fs_root.to_path_buf(),
        runner,
        env,
        allow_degraded: false,
        min_installer_version: "2026.10.01".parse::<Calver>().unwrap(),
        manifest_base: String::new(),
        manifest_fallback: None,
        health_base: String::new(),
        probe_204: Vec::new(),
        node_ids: || None,
        check_root: false,
    }
}

fn meshmud_pin(bytes: &[u8]) -> String {
    format!(
        "\n[pkg.meshmud.target.x86_64-unknown-linux-musl]\nurl = \"https://example.invalid/meshmud\"\nsha256 = \"{}\"\nsize = {}\n",
        node111::util::hash::sha256_bytes(bytes),
        bytes.len()
    )
}

/// §19 L1 at the installer's extraction: a payload that disagrees with the
/// manifest's Layer 5 pins is never promoted (no release dir, no debris, no flip).
#[test]
fn stage_refuses_payload_that_disagrees_with_layer5_pins() {
    let payload = common::build_payload_with(&[("bin/meshmud", MESHMUD)]);
    for (extra, needle) in [
        (String::new(), "pins no meshmud"),
        (meshmud_pin(b"another meshmud build"), "bin/meshmud size"),
    ] {
        let (_served, manifest) = stage_fixture(&payload, &extra);
        let node = tempfile::tempdir().unwrap();
        let fs_root = tempfile::tempdir().unwrap();
        let layout = DaemonLayout {
            root: node.path().join("var/lib/111"),
            etc: fs_root.path().join("etc/111"),
        };
        std::fs::create_dir_all(layout.state_dir()).unwrap();
        let runner = MockRunner::new(Vec::<(String, Output)>::new());
        let env = MapEnv::new();
        let ctx = stage_ctx(&layout, fs_root.path(), &runner, &env);
        let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
        let err = node111::install::stage::run(&ctx, &fetcher, &manifest).unwrap_err();
        assert!(
            err.to_string().contains(needle),
            "wanted {needle:?} in: {err}"
        );
        let releases = layout.root.join("releases");
        assert!(!releases.join(RELEASE).exists());
        let debris: Vec<_> = std::fs::read_dir(&releases).unwrap().collect();
        assert!(debris.is_empty(), "extraction debris left: {debris:?}");
        assert!(!layout.current_release().exists());
    }
}

/// The "already staged" content probe also checks the Layer 5 pins: a prior
/// release dir that passes its own payload manifest but carries an unpinned
/// bin/meshmud is re-extracted from the pinned tarball, not accepted as-is.
#[test]
fn stage_probe_rejects_a_release_dir_with_an_unpinned_layer5_asset() {
    let (_served, manifest) = stage_fixture(&common::build_payload(), "");
    let node = tempfile::tempdir().unwrap();
    let fs_root = tempfile::tempdir().unwrap();
    let layout = DaemonLayout {
        root: node.path().join("var/lib/111"),
        etc: fs_root.path().join("etc/111"),
    };
    std::fs::create_dir_all(layout.state_dir()).unwrap();
    let runner = MockRunner::new(Vec::<(String, Output)>::new());
    let env = MapEnv::new();
    let ctx = stage_ctx(&layout, fs_root.path(), &runner, &env);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let release = node111::install::stage::run(&ctx, &fetcher, &manifest).unwrap();
    assert!(release.join("bin/111").exists());

    // A planted asset the payload manifest does not list: verify_tree alone passes.
    std::fs::write(release.join("bin/meshmud"), MESHMUD).unwrap();
    assert!(node111::daemon::updater::stage::verify_tree(&release).is_ok());

    let again = node111::install::stage::run(&ctx, &fetcher, &manifest).unwrap();
    assert_eq!(again, release);
    assert!(
        !release.join("bin/meshmud").exists(),
        "the probe must not accept a release dir carrying an unpinned meshmud"
    );
    assert!(release.join("bin/111").exists());
    manifest
        .verify_layer5_tree(&release, "x86_64-unknown-linux-musl")
        .unwrap();
}

// --- the presence venv (Layer 5 §14) ----------------------------------------

const PRESENCE_LOCK: &[u8] = b"meshtastic==2.7.11 --hash=sha256:abcd\n";

/// `[presence-lock]` pinning `bytes`.
fn presence_pin(bytes: &[u8]) -> String {
    format!(
        "\n[presence-lock]\nurl = \"https://example.invalid/meshtastic-presence-lock.txt\"\nsha256 = \"{}\"\nsize = {}\n",
        node111::util::hash::sha256_bytes(bytes),
        bytes.len()
    )
}

/// The install script without its `python3` and venv `bin/pip` steps (the
/// fake python runs them: `fake_python::Routed`).
fn without_python(script: Vec<(String, Output)>) -> Vec<(String, Output)> {
    script
        .into_iter()
        .filter(|(cmd, _)| {
            let program = cmd.split(' ').next().unwrap_or_default();
            program != "python3" && !Path::new(program).ends_with("bin/pip")
        })
        .collect()
}

/// A fresh install builds `venvs/presence` from the lock the signed manifest
/// pins (the build venv's own pip downloads the closure into the cache, then
/// installs from it only), before step 7 hands `venvs/` to node111; a re-run of
/// the same release leaves the venv alone.
#[test]
fn install_builds_the_presence_venv_from_the_pinned_lock() {
    let payload = common::build_payload_with(&[(layer5::PRESENCE_LOCK, PRESENCE_LOCK)]);
    let flow = setup_with(None, payload, &presence_pin(PRESENCE_LOCK));
    let env = base_env("debian");
    let py = fake_python::FakePython::new();
    let mock = MockRunner::new(without_python(script(&flow.layout, false, true)));
    let runner = fake_python::Routed::new(&mock, &py);
    let ctx = ctx_for(&flow, &runner, &env, false);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let receipt = run_with_components(&ctx, &fetcher, &harness_components())
        .unwrap_or_else(|e| panic!("install failed: {e:#}\ncalls: {:?}", runner.order()));
    assert_eq!(receipt.version, RELEASE);
    assert!(
        receipt.degrade_branches.is_empty(),
        "{:?}",
        receipt.degrade_branches
    );
    mock.assert_exhausted();

    let root = &flow.layout.root;
    let lock = root
        .join("releases")
        .join(RELEASE)
        .join(layer5::PRESENCE_LOCK);
    let cache = presence::cache_dir(root);
    let calls = py.calls();
    let find = |want: &dyn Fn(&str) -> bool| {
        calls
            .iter()
            .position(|c| want(c))
            .unwrap_or_else(|| panic!("call missing: {calls:?}"))
    };
    let builds = presence::builds_dir(root);
    let venv = find(&|c: &str| c.starts_with(&format!("python3 -m venv {}/", builds.display())));
    let download = find(&|c: &str| {
        c.starts_with(&builds.to_string_lossy().into_owned())
            && c.ends_with(&format!(
                "/bin/pip download --require-hashes -r {} -d {}",
                lock.display(),
                cache.display()
            ))
    });
    let install = find(&|c: &str| {
        c.ends_with(&format!(
            "/bin/pip install --require-hashes -r {} --no-index --find-links {}",
            lock.display(),
            cache.display()
        ))
    });
    assert!(venv < download && download < install, "{calls:?}");
    // built while the installer still holds the tree; step 7 then hands it over
    let built = runner
        .position(&format!("python3 -m venv {}/", builds.display()))
        .unwrap();
    let step7 = runner.position("id node111").unwrap();
    assert!(built < step7, "{:?}", runner.order());

    let target = std::fs::read_link(presence::venv_dir(root)).unwrap();
    assert!(target.starts_with("presence.d"), "{target:?}");
    assert!(presence::python(root).is_file());
    assert_eq!(
        std::fs::read(presence::venv_dir(root).join("installed-lock.txt")).unwrap(),
        PRESENCE_LOCK
    );
    assert!(presence::integrity_ok(root, &lock));
    let status = presence::status(root).unwrap();
    assert!(status.ok, "{status:?}");
    assert_eq!(
        status.lock_sha256,
        node111::util::hash::sha256_bytes(PRESENCE_LOCK)
    );
    // the reader's interpreter, as the daemon will look for it
    assert_eq!(
        node111::daemon::meshtastic::MeshtasticConfig::production(&flow.layout, false)
            .reader_python,
        presence::python(root)
    );

    // --- re-run of the same release: the venv is intact, nothing rebuilds ---
    let before = py.calls().len();
    let mock2 = MockRunner::new(without_python(script(&flow.layout, true, true)));
    let runner2 = fake_python::Routed::new(&mock2, &py);
    let ctx2 = ctx_for(&flow, &runner2, &env, false);
    run_with_components(&ctx2, &fetcher, &harness_components())
        .unwrap_or_else(|e| panic!("re-run failed: {e:#}\ncalls: {:?}", runner2.order()));
    mock2.assert_exhausted();
    let rerun = py.calls()[before..].to_vec();
    let (builds_s, cache_s) = (
        builds.to_string_lossy().into_owned(),
        cache.to_string_lossy().into_owned(),
    );
    assert!(
        !rerun
            .iter()
            .any(|c| c.contains(&builds_s) || c.contains(&cache_s)),
        "the re-run touched the presence venv: {rerun:?}"
    );
    // (step 5 re-downloads only the rns closure and the components' closures (lxmf),
    // each with its own tool venv)
    assert!(
        rerun.iter().all(|c| {
            c.contains(node111::install::packages::RNS_PIP_VENV)
                || c.contains(node111::install::packages::COMPONENTS_PIP_VENV)
        }),
        "{rerun:?}"
    );
    assert_eq!(
        std::fs::read_link(presence::venv_dir(root)).unwrap(),
        target
    );
}

/// A presence venv that cannot be built never fails the install: the release
/// is staged and promoted, no venv appears, and the status says why (a hash
/// mismatch after a failed download; then no python3). Once fixed, the next
/// run — the "already staged" path — builds it.
#[test]
fn install_survives_a_presence_venv_failure() {
    let payload = common::build_payload_with(&[(layer5::PRESENCE_LOCK, PRESENCE_LOCK)]);
    let (_served, manifest) = stage_fixture(&payload, &presence_pin(PRESENCE_LOCK));
    let node = tempfile::tempdir().unwrap();
    let fs_root = tempfile::tempdir().unwrap();
    let layout = DaemonLayout {
        root: node.path().join("var/lib/111"),
        etc: fs_root.path().join("etc/111"),
    };
    std::fs::create_dir_all(layout.state_dir()).unwrap();
    let py = fake_python::FakePython::new();
    py.fail_download(true);
    py.fail_install(true);
    let env = MapEnv::new();
    let ctx = stage_ctx(&layout, fs_root.path(), &py, &env);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let root = &layout.root;

    let release = node111::install::stage::run(&ctx, &fetcher, &manifest)
        .unwrap_or_else(|e| panic!("a presence failure failed the stage step: {e:#}"));
    assert!(release.join("bin/111").exists());
    assert!(layout.current_release().join("bin/111").exists());
    assert!(std::fs::symlink_metadata(presence::venv_dir(root)).is_err());
    assert_eq!(
        std::fs::read_dir(presence::builds_dir(root))
            .unwrap()
            .count(),
        0,
        "the failed build is removed"
    );
    let status = presence::status(root).unwrap();
    assert!(!status.ok && !status.previous_kept, "{status:?}");
    assert_eq!(status.code, "presence_venv_failed");
    let reason = presence::unavailable_reason(root).unwrap();
    assert!(reason.starts_with("The presence reader is off"), "{reason}");
    assert!(reason.contains("DO NOT MATCH THE HASHES"), "{reason}");
    assert!(reason.contains("downloading them failed too"), "{reason}");

    // no python3 at all: recorded as such, still not fatal
    py.set_missing(true);
    assert_eq!(
        node111::install::stage::presence_venv(&ctx, &manifest, &release),
        Outcome::Unavailable {
            error: PresenceVenvError::NoPython3,
            previous_kept: false
        }
    );
    assert_eq!(presence::status(root).unwrap().code, "presence_no_python");

    // fixed: the next install run (already staged) builds it
    py.set_missing(false);
    py.fail_download(false);
    py.fail_install(false);
    let again = node111::install::stage::run(&ctx, &fetcher, &manifest).unwrap();
    assert_eq!(again, release);
    assert!(presence::integrity_ok(
        root,
        &release.join(layer5::PRESENCE_LOCK)
    ));
    assert_eq!(presence::unavailable_reason(root), None);

    // a manifest without the reader runs no python at all
    let (_served2, plain) = stage_fixture(&common::build_payload(), "");
    let silent = MockRunner::new(Vec::<(String, Output)>::new());
    let ctx2 = stage_ctx(&layout, fs_root.path(), &silent, &env);
    assert_eq!(
        node111::install::stage::presence_venv(&ctx2, &plain, &release),
        Outcome::NotShipped
    );
    silent.assert_exhausted();
}

/// A presence venv that cannot be built is a receipt degrade branch (step 6),
/// with the reason its build recorded — and still never fails the install.
#[test]
fn a_failed_presence_venv_is_a_receipt_degrade_branch() {
    let payload = common::build_payload_with(&[(layer5::PRESENCE_LOCK, PRESENCE_LOCK)]);
    let flow = setup_with(None, payload, &presence_pin(PRESENCE_LOCK));
    let env = base_env("debian");
    let py = fake_python::FakePython::new();
    py.fail_install(true);
    let mock = MockRunner::new(without_python(script(&flow.layout, false, true)));
    let runner = fake_python::Routed::new(&mock, &py);
    let ctx = ctx_for(&flow, &runner, &env, false);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let receipt = run_with_components(&ctx, &fetcher, &harness_components())
        .unwrap_or_else(|e| panic!("install failed: {e:#}\ncalls: {:?}", runner.order()));
    mock.assert_exhausted();
    let root = &flow.layout.root;
    assert!(std::fs::symlink_metadata(presence::venv_dir(root)).is_err());
    let reason = presence::unavailable_reason(root).unwrap();
    let branches: Vec<_> = receipt
        .degrade_branches
        .iter()
        .filter(|b| b.starts_with("presence venv unavailable: "))
        .collect();
    assert_eq!(branches.len(), 1, "{:?}", receipt.degrade_branches);
    assert!(branches[0].ends_with(&reason), "{branches:?} vs {reason}");
    assert!(
        branches[0].contains("DO NOT MATCH THE HASHES"),
        "{branches:?}"
    );
    // … and it is what the receipt on disk says
    let written = Receipt::read(&root.join("receipt.json")).unwrap().unwrap();
    assert_eq!(written.degrade_branches, receipt.degrade_branches);
}

/// A fresh Debian/Ubuntu: `python3` + `python3-venv`, but no pip module
/// ("No module named pip" — `python3-pip` is not in the package set). The rns
/// closure is still prefetched into `cache/packages/python/` (the daemon's
/// offline rns venv build needs it, or the node has no transport): a
/// throwaway venv's own pip downloads it, the host's `python3 -m pip` is
/// never asked, and the tool venv is gone before `cache/` is hashed.
#[test]
fn rns_closure_is_prefetched_without_a_host_pip() {
    let flow = setup(None);
    let env = base_env("debian");
    let py = fake_python::FakePython::new();
    py.no_host_pip(true);
    let mock = MockRunner::new(without_python(script(&flow.layout, false, true)));
    let runner = fake_python::Routed::new(&mock, &py);
    let ctx = ctx_for(&flow, &runner, &env, false);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let receipt = run_with_components(&ctx, &fetcher, &harness_components())
        .unwrap_or_else(|e| panic!("install failed: {e:#}\ncalls: {:?}", runner.order()));
    mock.assert_exhausted();
    assert!(
        receipt.degrade_branches.is_empty(),
        "no transport stub on a fresh Debian: {:?}",
        receipt.degrade_branches
    );
    // the package set stays pip-free (python3-pip recommends build tools)
    assert_eq!(
        node111::install::packages::packages_for(node111::install::packages::Family::Debian),
        ["python3", "python3-venv", "iw", "ca-certificates"]
    );

    let root = &flow.layout.root;
    let tool = root.join(node111::install::packages::RNS_PIP_VENV);
    let cache = root.join("cache/packages/python");
    let calls = py.calls();
    assert!(
        !calls.iter().any(|c| c.starts_with("python3 -m pip")),
        "the host pip was asked: {calls:?}"
    );
    let venv = calls
        .iter()
        .position(|c| *c == format!("python3 -m venv {}", tool.display()))
        .unwrap_or_else(|| panic!("no tool venv: {calls:?}"));
    let download = calls
        .iter()
        .position(|c| {
            *c == format!(
                "{}/bin/pip download --require-hashes -r {}/rns-lock.txt -d {}",
                tool.display(),
                cache.display(),
                cache.display()
            )
        })
        .unwrap_or_else(|| panic!("no rns closure download: {calls:?}"));
    assert!(venv < download, "{calls:?}");
    assert!(
        std::fs::symlink_metadata(&tool).is_err(),
        "the tool venv is removed"
    );
    assert!(
        receipt.cache_hashes.keys().all(|k| !k.contains(".rns-pip")),
        "{:?}",
        receipt.cache_hashes.keys()
    );
    assert!(receipt
        .cache_hashes
        .contains_key("packages/python/rns-lock.txt"));

    // no python3 venv at all: the transport stub degrade, never an install error
    let flow = setup(None);
    let py = fake_python::FakePython::new();
    py.fail_venv(true);
    let mock = MockRunner::new(without_python(script(&flow.layout, false, true)));
    let runner = fake_python::Routed::new(&mock, &py);
    let ctx = ctx_for(&flow, &runner, &env, false);
    let receipt = run_with_components(&ctx, &fetcher, &harness_components())
        .unwrap_or_else(|e| panic!("install failed: {e:#}\ncalls: {:?}", runner.order()));
    mock.assert_exhausted();
    assert_eq!(
        receipt.degrade_branches,
        [
            "python3/venv absent after package step: rns closure not prefetched; transport stub",
            "component lxmf: python3/venv absent, closure not cached"
        ]
    );
    assert!(std::fs::symlink_metadata(
        flow.layout
            .root
            .join(node111::install::packages::RNS_PIP_VENV)
    )
    .is_err());
}

/// The daemon's user in the ownership tests: any uid and gid but root's.
const NODE: (u32, u32) = (54321, 54321);

fn is_root() -> bool {
    // SAFETY: geteuid(2) cannot fail and touches no memory.
    unsafe { libc::geteuid() == 0 }
}

/// uid, gid and mode of the entry itself.
fn who(path: &Path) -> (u32, u32, u32) {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    (m.uid(), m.gid(), m.mode() & 0o7777)
}

/// The layout of `install::layout`: what is root's, what is `node111`'s.
fn assert_layout(root: &Path) {
    let (uid, gid) = NODE;
    for shared in ["", "state"] {
        assert_eq!(who(&root.join(shared)), (0, gid, 0o1775), "{shared:?}");
    }
    for dir in ["releases", "cache", "cache/packages"] {
        assert_eq!(who(&root.join(dir)), (0, 0, 0o755), "{dir}");
    }
    for file in ["receipt.json", "state/floor.json"] {
        assert_eq!(who(&root.join(file)), (0, 0, 0o644), "{file}");
    }
    assert_eq!(who(&root.join("current")).0, 0);
    assert!(node111::install::layout::only_root_writes_tree(
        &root.join("releases")
    ));
    assert_eq!(who(&root.join("identity")), (uid, gid, 0o700));
    for own in ["state/staging", "state/offer.json", "rns", "venvs"] {
        let (u, g, _) = who(&root.join(own));
        assert_eq!((u, g), NODE, "{own}");
    }
    for inside in ["identity/keyset", "venvs/presence.d", "venvs/presence"] {
        assert_eq!(who(&root.join(inside)).0, uid, "{inside}");
    }
}

/// A runner that looks at the tree while the installer runs a build's own `bin/pip` as root.
struct Watch<'a> {
    inner: &'a dyn Runner,
    venvs: std::path::PathBuf,
    builds: std::sync::atomic::AtomicUsize,
}

impl Runner for Watch<'_> {
    fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<Output> {
        if Path::new(program).starts_with(&self.venvs) {
            for dir in [self.venvs.clone(), self.venvs.join("presence.d")] {
                assert_eq!(who(&dir), (0, 0, 0o755), "{program} in {}", dir.display());
            }
            self.builds
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.inner.run(program, args)
    }
    fn run_as(&self, user: &str, program: &str, args: &[&str]) -> anyhow::Result<Output> {
        self.inner.run_as(user, program, args)
    }
    fn run_stdin(&self, program: &str, args: &[&str], input: &[u8]) -> anyhow::Result<Output> {
        self.inner.run_stdin(program, args, input)
    }
}

/// `sh -c script` in `dir` as [`NODE`]: did it succeed?
fn as_node(dir: &Path, script: &str) -> bool {
    use std::os::unix::process::CommandExt;
    std::process::Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .uid(NODE.0)
        .gid(NODE.1)
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// What systemd did with the tree under a unit with `StateDirectory=`.
fn chown_all(root: &Path, owner: (u32, u32)) {
    let done = std::process::Command::new("chown")
        .args(["-hR", &format!("{}:{}", owner.0, owner.1)])
        .arg(root)
        .status()
        .unwrap();
    assert!(done.success());
}

/// Lab finding 1: a unit with `StateDirectory=` gave the whole tree to `node111`, releases and
/// `current` included, and root runs what is there. The installer sets the owners, and a re-run puts
/// such a tree right without running, following or trusting anything `node111` left in it.
#[test]
fn the_installer_owns_the_layout_and_puts_a_wrong_tree_right() {
    if !is_root() {
        eprintln!("skipped: handing a tree to another user needs root");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let payload = common::build_payload_with(&[(layer5::PRESENCE_LOCK, PRESENCE_LOCK)]);
    let flow = setup_with(None, payload, &presence_pin(PRESENCE_LOCK));
    let open = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(flow._node.path(), open).unwrap();
    let env = base_env("debian");
    let root = &flow.layout.root;
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let install = |user_exists: bool| {
        let py = fake_python::FakePython::new();
        let mut calls = script(&flow.layout, user_exists, true);
        if user_exists {
            calls = restarting(calls); // the release is put there anew
        }
        let mock = MockRunner::new(without_python(calls));
        let routed = fake_python::Routed::new(&mock, &py);
        let runner = Watch {
            inner: &routed,
            venvs: root.join("venvs"),
            builds: Default::default(),
        };
        let mut ctx = ctx_for(&flow, &runner, &env, false);
        ctx.node_ids = || Some(NODE);
        run_with_components(&ctx, &fetcher, &harness_components())
            .unwrap_or_else(|e| panic!("install failed: {e:#}\ncalls: {:?}", routed.order()));
        mock.assert_exhausted();
        runner.builds.into_inner()
    };
    assert!(install(false) > 0, "the presence venv is built");
    assert_layout(root);

    // the daemon's user cannot touch root's entries, and keeps every use of its own
    for refused in [
        "mv releases r",
        "mv cache c",
        "rm current",
        "ln -sfn /tmp current",
        "rm -f receipt.json",
        "rm -f state/floor.json",
        "mv state/floor.json state/f",
        "echo 1 > state/floor.json",
        "touch releases/x",
        "mv state s",
    ] {
        assert!(!as_node(root, refused), "node111 may not: {refused}");
    }
    assert!(as_node(
        root,
        "echo 1 > state/n && mv state/n state/offer.json"
    ));
    assert!(as_node(
        root,
        "mkdir -p node state/heal && touch node/db node/db-wal && rm node/db-wal"
    ));
    assert!(as_node(root, "mv identity q && mv q identity"));

    // the tree as StateDirectory= left it, and what node111 does with it
    let victim = flow.fs_root.path().join("victim");
    std::fs::write(&victim, b"root's").unwrap();
    let before = who(&victim);
    let evil = "#!/bin/sh\necho owned\n";
    let sha = node111::util::hash::sha256_bytes(evil.as_bytes());
    let plant = format!(
        "printf '{}' > releases/{RELEASE}/bin/111 && \
         sed -i 's|^[0-9a-f]*  bin/111$|{sha}  bin/111|' releases/{RELEASE}/share/payload.manifest && \
         cp -r releases/{RELEASE} releases/2026.10.11 && \
         echo '{{\"schema\":1,\"pending\":true,\"version\":\"x\",\"previous\":\"../../tmp\",\"deadline_epoch\":1,\"health_confirmed\":false}}' > state/update.json && \
         echo '{{\"schema\":1,\"highest_release\":\"9999.12.31\",\"highest_manifest_date\":\"\",\"highest_keychain_generation\":0}}' > state/floor.json && \
         sed -i 's/{RELEASE}/2999.01.01/' receipt.json && \
         echo x > cache/packages/python/evil.whl && \
         ln -sf {v} state/link && ln -sf {v} identity/link && ln -sf {v} link && \
         rm current && mkdir -p current/x && rm -r venvs/presence",
        evil.replace('\n', "\\n"),
        v = victim.display()
    );
    let release = root.join("releases").join(RELEASE);
    let unit = "etc/systemd/system/111node-update.service";
    for given_back in [false, true] {
        chown_all(root, NODE);
        assert!(as_node(root, &plant));
        node111::daemon::updater::stage::verify_tree(&release)
            .expect("its own listing vouches for it");
        if given_back {
            // by the update helper's unit: every owner is root, and the unit alone tells
            chown_all(root, (0, 0));
            let old = "[Service]\nStateDirectory=111\n";
            std::fs::write(flow.fs_root.path().join(unit), old).unwrap();
        }

        assert!(install(true) > 0, "the presence venv is built again");
        assert_layout(root);
        assert_ne!(
            std::fs::read_to_string(release.join("bin/111")).unwrap(),
            evil,
            "re-extracted from the pinned tarball"
        );
        assert!(
            !root.join("releases/2026.10.11").exists(),
            "never reverted to"
        );
        assert!(!root.join("state/update.json").exists());
        let floor = node111::floor::Floor::read(&root.join("state/floor.json"));
        assert_eq!(floor.unwrap().unwrap().highest_release, RELEASE);
        assert!(!root.join("cache/packages/python/evil.whl").exists());
        assert_eq!(who(&victim), before, "no link is followed");
        assert_eq!(who(&root.join("state/link")).0, NODE.0);
    }

    // a planted link where a directory belongs: never followed. The cache's is dropped, the others
    // are refused
    let elsewhere = flow.fs_root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::chown(&elsewhere, Some(NODE.0), None).unwrap();
    for name in ["cache", "releases", "state", "identity"] {
        std::fs::remove_dir_all(root.join(name)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(name)).unwrap();
        let claimed = node111::install::layout::claim(&flow.layout, Some(NODE), false);
        if name == "cache" {
            claimed.unwrap();
        } else {
            let e = format!("{:#}", claimed.unwrap_err());
            assert!(e.contains(name), "{name}: {e}");
            std::fs::remove_file(root.join(name)).unwrap();
        }
        assert_eq!(who(&elsewhere).0, NODE.0, "{name}: not followed");
    }
}

/// Lab finding 1, the other way: what `sudo 111 config` and the installer write into `state/` for the
/// daemon stays the daemon's to replace, and a file with a second name is not given away.
#[test]
fn what_root_gives_is_node111s_and_no_more() {
    if !is_root() {
        eprintln!("skipped: chown needs root");
        return;
    }
    use node111::install::layout;
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir_all(tree.join("a/b")).unwrap();
    std::fs::write(tree.join("a/b/f"), b"1").unwrap();
    std::fs::write(dir.path().join("shadow"), b"root's").unwrap();
    std::fs::hard_link(dir.path().join("shadow"), tree.join("a/hard")).unwrap();
    std::os::unix::fs::symlink("/etc", tree.join("a/etc")).unwrap();
    let e = layout::give(&tree, NODE).unwrap_err();
    assert!(format!("{e:#}").contains("more than one name"), "{e:#}");
    for given in ["", "a", "a/b", "a/b/f", "a/etc"] {
        assert_eq!(who(&tree.join(given)).0, NODE.0, "{given:?}");
    }
    assert_eq!(who(&dir.path().join("shadow")).0, 0);
    assert_eq!(who(Path::new("/etc")).0, 0);
}

/// Lab finding 5: `111 install` from a shell with `umask 077` left `/etc/111` and every directory it
/// made closed to the daemon. The umask is the whole process's, so the test runs itself again in one
/// that has it.
#[test]
fn an_install_under_a_tight_umask_is_readable_by_the_daemon() {
    const NAME: &str = "an_install_under_a_tight_umask_is_readable_by_the_daemon";
    if std::env::var_os("NODE111_TEST_UMASK").is_none() {
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", "umask 077; exec \"$0\" --exact \"$1\""])
            .arg(exe)
            .arg(NAME)
            .env("NODE111_TEST_UMASK", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return;
    }
    let flow = setup(None);
    let (root, sys) = (&flow.layout.root, flow.fs_root.path());
    assert_eq!(who(root).2, 0o700, "the umask is tight here");
    let env = base_env("debian");
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let install = |user_exists: bool, restarted: bool| {
        let mut calls = script(&flow.layout, user_exists, true);
        if restarted {
            calls = restarting(calls);
        }
        let runner = MockRunner::new(calls);
        let ctx = ctx_for(&flow, &runner, &env, false);
        run_with_components(&ctx, &fetcher, &harness_components())
            .unwrap_or_else(|e| panic!("install failed: {e:#}\ncalls: {:?}", runner.calls()));
    };
    install(false, false);
    fn closed(dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                if who(&path).2 & 0o055 != 0o055 {
                    out.push(path.display().to_string());
                } else {
                    closed(&path, out);
                }
            }
        }
    }
    let own = [root.join("identity").display().to_string()];
    let mut found = Vec::new();
    closed(root, &mut found);
    closed(sys, &mut found);
    assert_eq!(found, own);
    assert_eq!(who(&sys.join("etc/111/env")).2, 0o640);
    assert_eq!(
        who(&root.join("cache/packages/python/rns-lock.txt")).2,
        0o644
    );

    // a closed /etc/111 from before: opened to the daemon's group, to nobody else, and only once
    let chmod = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap()
    };
    let etc = sys.join("etc/111");
    chmod(&etc, 0o700);
    install(true, true); // it could not read its configuration
    assert_eq!(who(&etc).2, 0o750);
    install(true, false);
    assert_eq!(who(&etc).2, 0o750);

    // what such a run left in root's own directories: opened, not downloaded again
    let release = root.join("releases").join(RELEASE);
    let python = root.join("cache/packages/python");
    let (listing, binary) = (
        release.join("share/payload.manifest"),
        release.join("bin/111"),
    );
    chmod(&listing, 0o600);
    chmod(&binary, 0o700);
    for dir in [
        &release.join("bin"),
        &release.join("share"),
        &release,
        &python,
    ] {
        chmod(dir, 0o700);
    }
    install(true, false);
    found.clear();
    closed(root, &mut found);
    assert_eq!(found, own);
    assert_eq!((who(&listing).2, who(&binary).2), (0o644, 0o755));
}

/// The host around a release: a daemon that runs what `current` named when it was last started, and
/// says so at `/api/status`.
struct Systemd<'a> {
    flow: &'a Flow,
    calls: std::sync::Mutex<Vec<String>>,
}

impl Systemd<'_> {
    fn status(&self) -> std::path::PathBuf {
        self.flow._served.path().join("api/status")
    }

    fn says(&self, release: &str) {
        std::fs::create_dir_all(self.status().parent().unwrap()).unwrap();
        let body = format!(r#"{{"schema":1,"node":{{"version":"{release}"}}}}"#);
        std::fs::write(self.status(), body).unwrap();
    }

    fn runs(&self) -> String {
        let body = std::fs::read(self.status()).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        body["node"]["version"].as_str().unwrap().to_string()
    }

    /// The calls that start the daemon, since the last look.
    fn starts(&self) -> Vec<String> {
        let mut calls = std::mem::take(&mut *self.calls.lock().unwrap());
        calls.retain(|c| {
            c.contains("111node.service") && (c.contains(" restart ") || c.contains("--now"))
        });
        calls
    }
}

impl Runner for Systemd<'_> {
    fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<Output> {
        let starts = args.contains(&"restart") || !self.status().exists();
        if program == "systemctl" && args.contains(&"111node.service") && starts {
            let current = node111::update_helper::current_version(&self.flow.layout);
            self.says(&current.unwrap());
        }
        let call = format!("{program} {}", args.join(" "));
        self.calls.lock().unwrap().push(call);
        let loopback = "127.0.0.1\n";
        Ok(out(0, if program == "hostname" { loopback } else { "" }))
    }

    fn run_as(&self, _: &str, program: &str, args: &[&str]) -> anyhow::Result<Output> {
        self.run(program, args)
    }
}

const RESTART: &str = "systemctl restart 111node-update.path 111node.service";
const NO_CHANGE: &str = "systemctl enable --now 111node.service 111node-update.path";

/// Lab finding 8: an install over a running node restarts the daemon when the release, a unit or the
/// configuration changed, and only then.
#[test]
fn an_upgrade_restarts_the_daemon_and_a_rerun_does_not() {
    const NEWER: &str = "2026.11.01";
    let flow = setup(None);
    let env = base_env("debian");
    let host = Systemd {
        flow: &flow,
        calls: Default::default(),
    };
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let ctx = ctx_for(&flow, &host, &env, false);
    let install = || {
        run_with_components(&ctx, &fetcher, &harness_components())
            .unwrap_or_else(|e| panic!("install failed: {e:#}"));
        (host.runs(), host.starts())
    };
    assert_eq!(install(), (RELEASE.into(), vec![RESTART.into()]));
    assert_eq!(install(), (RELEASE.into(), vec![NO_CHANGE.into()]));

    // a newer release, over an update whose probation ran out unconfirmed
    publish(&flow, NEWER, NEWER);
    let journal = flow.layout.state_dir().join("update.json");
    node111::probation::Journal {
        schema: 1,
        pending: true,
        version: RELEASE.into(),
        previous: "2026.10.01".into(),
        deadline_epoch: 1,
        health_confirmed: false,
        ..Default::default()
    }
    .write(&journal)
    .unwrap();
    let previous = flow.layout.root.join("releases/2026.10.01/bin");
    std::fs::create_dir_all(&previous).unwrap();
    std::fs::write(previous.join("111"), "x").unwrap();
    assert_eq!(install(), (NEWER.into(), vec![RESTART.into()]));
    let guard = node111::update_guard::run_with(&flow.layout, &host, u64::MAX);
    assert_eq!(guard.reverted, None, "an old probation does not undo it");
    host.starts();
    assert_eq!(install(), (NEWER.into(), vec![NO_CHANGE.into()]));

    // the run before ended between the flip and the restart
    host.says(RELEASE);
    assert_eq!(install(), (NEWER.into(), vec![RESTART.into()]));

    // a unit of another text
    let unit = flow
        .fs_root
        .path()
        .join("etc/systemd/system/111node.service");
    std::fs::write(&unit, "[Service]\nStateDirectory=111\n").unwrap();
    assert_eq!(install(), (NEWER.into(), vec![RESTART.into()]));

    // a daemon that stays the old one is not a verified install
    host.says(RELEASE);
    let e = node111::install::verify::wait_healthy(&ctx, 0).unwrap_err();
    let e = e.to_string();
    assert!(e.contains(NEWER) && e.contains(RELEASE), "{e}");
}

/// A [`Systemd`] with a (fake) Python.
struct WithPython<'a>(&'a Systemd<'a>, &'a fake_python::FakePython);

impl Runner for WithPython<'_> {
    fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<Output> {
        match program == "python3" || program.ends_with("bin/pip") {
            true => self.1.run(program, args),
            false => self.0.run(program, args),
        }
    }

    fn run_as(&self, _: &str, program: &str, args: &[&str]) -> anyhow::Result<Output> {
        self.run(program, args)
    }
}

/// The reader looks for its environment when the daemon starts, so the install that builds one the
/// daemon did not have ("running `111 install` again downloads them") restarts it, and only that one.
#[test]
fn a_rerun_that_builds_the_readers_environment_restarts_the_daemon() {
    let payload = common::build_payload_with(&[(layer5::PRESENCE_LOCK, PRESENCE_LOCK)]);
    let flow = setup_with(None, payload, &presence_pin(PRESENCE_LOCK));
    let env = base_env("debian");
    let host = Systemd {
        flow: &flow,
        calls: Default::default(),
    };
    let py = fake_python::FakePython::new();
    let runner = WithPython(&host, &py);
    let ctx = ctx_for(&flow, &runner, &env, false);
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let install = |fails| {
        py.fail_install(fails);
        run_with_components(&ctx, &fetcher, &harness_components())
            .unwrap_or_else(|e| panic!("install failed: {e:#}"));
        host.starts()
    };
    assert_eq!(install(true), [RESTART], "a new node, without the reader");
    assert_eq!(install(true), [NO_CHANGE]);
    assert_eq!(install(false), [RESTART], "it has its environment now");
    assert_eq!(install(false), [NO_CHANGE]);
}

/// A host whose daemon starts under the old unit in the middle of an install: `node111` has the tree
/// again when step 7 begins.
struct TakenBack<'a>(&'a Systemd<'a>);

impl Runner for TakenBack<'_> {
    fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<Output> {
        if program == "id" {
            chown_all(&self.0.flow.layout.root, NODE);
        }
        self.0.run(program, args)
    }

    fn run_as(&self, _: &str, program: &str, args: &[&str]) -> anyhow::Result<Output> {
        self.run(program, args)
    }
}

/// Review of lab finding 1: until step 7 replaces it, the old unit can hand the staged release to
/// `node111`. Such a run does not end as an install, and the next one puts the tree right.
#[test]
fn a_release_taken_back_during_the_install_is_not_installed() {
    if !is_root() {
        eprintln!("skipped: handing a tree to another user needs root");
        return;
    }
    let flow = setup(None);
    let env = base_env("debian");
    let host = Systemd {
        flow: &flow,
        calls: Default::default(),
    };
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let install = |runner: &dyn Runner| {
        let mut ctx = ctx_for(&flow, runner, &env, false);
        ctx.node_ids = || Some(NODE);
        run_with_components(&ctx, &fetcher, &harness_components())
    };
    let e = install(&TakenBack(&host)).unwrap_err();
    assert!(
        format!("{e:#}").contains("run `111 install` again"),
        "{e:#}"
    );
    assert!(host.starts().is_empty(), "root's guard runs nothing of it");
    install(&host).unwrap();
    let releases = flow.layout.root.join("releases");
    assert!(node111::install::layout::only_root_writes_tree(&releases));
}

/// Review of lab finding 1: a receipt and a floor that are dropped take the downgrade check with them, so
/// the release `current` names counts too.
#[test]
fn a_dropped_receipt_does_not_open_a_downgrade() {
    const NEWER: &str = "2026.11.01";
    let flow = setup(None);
    let env = base_env("debian");
    let host = Systemd {
        flow: &flow,
        calls: Default::default(),
    };
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let mut ctx = ctx_for(&flow, &host, &env, false);
    ctx.node_ids = || is_root().then_some(NODE);
    let install = || run_with_components(&ctx, &fetcher, &harness_components());
    publish(&flow, NEWER, NEWER);
    install().unwrap();
    let root = &flow.layout.root;
    if is_root() {
        chown_all(root, NODE); // dropped by the installer
    } else {
        std::fs::remove_file(root.join("receipt.json")).unwrap();
        std::fs::remove_file(root.join("state/floor.json")).unwrap();
    }
    publish(&flow, RELEASE, RELEASE); // a stale mirror, or an old signed manifest played again
    let e = install().unwrap_err();
    assert!(e.to_string().contains("downgrade"), "{e:#}");
    let current = node111::update_helper::current_version(&flow.layout);
    assert_eq!(current.as_deref(), Some(NEWER));
    assert!(!root.join("receipt.json").exists() && !root.join("state/floor.json").exists());

    publish(&flow, NEWER, NEWER);
    install().unwrap();
}

/// Replace the manifest `flow` serves with one of `release`, dated `date`.
fn publish(flow: &Flow, release: &str, date: &str) {
    let (newer, _) = served_dir_with(release, common::build_payload(), "");
    let manifest = newer.path().join("channel-111-stable.toml");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let text = text.replacen(
        &format!("date = \"{release}\""),
        &format!("date = \"{date}\""),
        1,
    );
    std::fs::write(&manifest, text).unwrap();
    sign_served(newer.path(), flow.port);
    for name in ["channel-111-stable.toml", "channel-111-stable.toml.minisig"] {
        std::fs::copy(newer.path().join(name), flow._served.path().join(name)).unwrap();
    }
}

/// Lab finding 9: an installer upgrade raises every dimension of the floor, so a signed manifest from
/// before it is refused afterwards; nothing lowers one.
#[test]
fn an_upgrade_raises_the_floor() {
    use node111::floor::Floor;
    let flow = setup(None);
    let env = base_env("debian");
    let host = Systemd {
        flow: &flow,
        calls: Default::default(),
    };
    let fetcher = node111::util::http::Fetcher::new(Duration::from_secs(10), 64 << 20).unwrap();
    let ctx = ctx_for(&flow, &host, &env, false);
    let install = || run_with_components(&ctx, &fetcher, &harness_components());
    let path = flow.layout.state_dir().join("floor.json");
    let floor = |release: &str, date: &str, generation: u32| Floor {
        schema: 1,
        highest_release: release.into(),
        highest_manifest_date: date.into(),
        highest_keychain_generation: generation,
    };
    let read = || Floor::read(&path).unwrap().unwrap();
    install().unwrap();
    let generation = read().highest_keychain_generation;
    assert_eq!(read(), floor(RELEASE, RELEASE, generation));

    publish(&flow, "2026.10.12.2", "2026.10.13");
    install().unwrap();
    assert_eq!(read(), floor("2026.10.12.2", "2026.10.13", generation));
    publish(&flow, "2026.10.12.10", "2026.10.20"); // `.10` is above `.2`, though not as text
    install().unwrap();
    let raised = floor("2026.10.12.10", "2026.10.20", generation);
    assert_eq!(read(), raised);

    // replayed: the helper asks the same floor (`Floor::refuses`)
    publish(&flow, "2026.10.12.10", "2026.10.13");
    assert!(install().is_err());
    assert_eq!(read(), raised);

    // never lowered, in any dimension
    let (_served, manifest) = stage_fixture(&common::build_payload(), "");
    floor("2027.01.01", "2026.10.01", 9).write(&path).unwrap();
    Floor::raise(&path, &manifest).unwrap();
    assert_eq!(read(), floor("2027.01.01", RELEASE, 9));
}

/// Lab finding 11: a stop signals 111d alone, and the unit gives its ordered stop the time it may take
/// (`daemon_main`'s end): the components one after the other, the store, then the other children together
/// after the radio client's last write.
#[test]
fn the_unit_leaves_room_for_the_ordered_stop() {
    use node111::daemon::{supervise::KILL_WAIT, CHILD_STOP_GRACE};
    let unit = supervise::UNIT;
    let value = |key: &str| {
        unit.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
    };
    assert_eq!(value("KillMode"), Some("mixed"));
    let child = CHILD_STOP_GRACE + KILL_WAIT;
    let store = Duration::from_secs(5);
    let client = Duration::from_secs(5);
    let stop = child * manifest::load_embedded().len() as u32 + store + client + child;
    let room: u64 = value("TimeoutStopSec").unwrap().parse().unwrap();
    assert!(
        Duration::from_secs(room) > stop * 3 / 2,
        "{room} s for {stop:?}"
    );
}

/// Lab finding 1: `sudo 111 identity generate` (and `restore`) writes key files into `identity/`, which
/// is node111's: through a link there root would write them wherever node111 says.
#[test]
fn an_identity_verb_writes_through_no_link() {
    let (root, elsewhere) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let generate = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_111"))
            .args(["identity", "generate"])
            .env("NODE111_ROOT", root.path())
            .output()
            .unwrap()
    };
    let dir = root.path().join("identity");
    std::os::unix::fs::symlink(elsewhere.path(), &dir).unwrap();
    let refused = generate();
    assert!(!refused.status.success());
    let says = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(says.contains("is a link"), "{says}");
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    std::fs::remove_file(&dir).unwrap();
    assert!(generate().status.success());
}
