//! T11 acceptance: root update-helper + update-guard on temp roots with an
//! injected clock + scripted systemctl — promote happy path, bad staged hash,
//! replayed manifest, probation finalize + prune, prune-during-probation
//! refused, F2 crash-before-READY revert, F3 READY-but-503 revert, and the
//! Layer 5 cross-check on the tree the helper extracts itself (§19 L1).
//!
//! Layer 7 L3 (`7-relay/README.md` §9.5 T3; I14, G12): the helper refuses a
//! manifest whose `min-upgrade-from` is above the installed release and flips
//! nothing; a bundle staged the way `111 update --from` stages it (the daemon's
//! own staging functions, an `http://` LAN `payload.url`, a planted staged tree)
//! is checked exactly as an internet one. Every fixture is signed with the
//! minisign CLI and the throwaway test key (`.github/workflows/ci.yml` installs
//! it in CI); every root is a scratch tempdir.

mod common;

use node111::daemon::DaemonLayout;
use node111::probation::{
    Awake, Journal, Now, Signal, PROBATION_BOOTS, PROBATION_SECS, UNHEARD_TIMES,
};
use node111::update_guard::{self, GuardReport};
use node111::update_helper::{self, HelperAction};
use node111::util::run::{Output, SystemRunner};
use std::path::{Path, PathBuf};

fn ok_out() -> Output {
    Output {
        status: 0,
        stdout: String::new(),
        stderr: String::new(),
    }
}

fn layout_at(root: &Path) -> DaemonLayout {
    std::fs::create_dir_all(root.join("state")).unwrap();
    DaemonLayout {
        root: root.to_path_buf(),
        etc: root.join("etc"),
    }
}

/// Create a release dir with a valid tree (bin/111 + share/kb + manifest).
fn make_release(root: &Path, version: &str) -> PathBuf {
    let dest = root.join("releases").join(version);
    std::fs::create_dir_all(&dest).unwrap();
    let tarball = common::build_payload();
    node111::daemon::updater::stage::stage_payload(
        &tarball,
        &node111::manifest::PinnedArtifact {
            name: "x86_64-unknown-linux-musl".into(),
            url: "http://x".into(),
            sha256: node111::util::hash::sha256_bytes(&tarball),
            size: tarball.len() as u64,
        },
        &root.join("releases"),
        &version.parse().unwrap(),
    )
    .unwrap();
    // stage_payload builds <ver>/{payload.tar.gz,tree}; promote layout = tree contents at top
    let staged = root.join("releases").join(version);
    let tree = staged.join("tree");
    for entry in std::fs::read_dir(&tree).unwrap() {
        let entry = entry.unwrap();
        std::fs::rename(entry.path(), staged.join(entry.file_name())).unwrap();
    }
    std::fs::remove_dir_all(staged.join("tree")).unwrap();
    std::fs::remove_file(staged.join("payload.tar.gz")).unwrap();
    dest
}

fn flip_to(root: &Path, version: &str) {
    let target = root.join("releases").join(version);
    let tmp = root.join(".current.tmp");
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(&target, &tmp).unwrap();
    std::fs::rename(&tmp, root.join("current")).unwrap();
}

fn current_basename(root: &Path) -> String {
    std::fs::read_link(root.join("current"))
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// Build a signed staging bundle (manifest + minisig + tarball) at staging/<ver>.
fn make_staging(root: &Path, version: &str) {
    make_staging_with(root, version, &common::build_payload(), "");
}

/// [`make_staging`] with a chosen tarball and extra manifest sections (Layer 5).
fn make_staging_with(root: &Path, version: &str, tarball: &[u8], extra: &str) {
    make_staging_min(root, version, "2026.10.01", tarball, extra);
}

/// The signed manifest text the fixtures use: `min-upgrade-from` and the
/// payload's `url` chosen by the caller.
fn manifest_text(
    version: &str,
    min_upgrade_from: &str,
    payload_url: &str,
    tarball: &[u8],
    extra: &str,
) -> String {
    format!(
        r#"manifest-version = 1
date = "{version}"
channel = "stable"
release = "{version}"
min-upgrade-from = "{min_upgrade_from}"

[pkg.111.target.x86_64-unknown-linux-musl]
url = "https://example.invalid/111"
sha256 = "{a64}"
size = 100

[payload.x86_64-unknown-linux-musl]
url = "{payload_url}"
sha256 = "{tsha}"
size = {tlen}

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

[[keychain]]
generation = 1
pubkey = "RWGen100000000000000000000000000000000000000000="
signature_by_previous = "untrusted comment: fixture\\nplaceholder"
{extra}"#,
        a64 = "a".repeat(64),
        tsha = node111::util::hash::sha256_bytes(tarball),
        tlen = tarball.len()
    )
}

/// [`make_staging_with`] with a chosen `min-upgrade-from` (§9.5 T3).
fn make_staging_min(root: &Path, version: &str, min: &str, tarball: &[u8], extra: &str) {
    let staged = root.join("state/staging").join(version);
    std::fs::create_dir_all(&staged).unwrap();
    let manifest = manifest_text(
        version,
        min,
        "https://example.invalid/payload.tar.gz",
        tarball,
        extra,
    );
    std::fs::write(staged.join("payload.tar.gz"), tarball).unwrap();
    let manifest_path = staged.join("channel-111-stable.toml");
    std::fs::write(&manifest_path, &manifest).unwrap();
    common::sign_file(&common::minisign_fixture_key(), &manifest_path);

    // daemon-side update-request
    let req = serde_json::json!({
        "schema": 1,
        "version": version,
        "manifest_sha256": node111::util::hash::sha256_bytes(manifest.as_bytes()),
        "staged_path": staged.to_string_lossy(),
        "requested_at": "2026-10-12T00:00:00Z",
    });
    std::fs::write(root.join("state/update-request.json"), req.to_string()).unwrap();
}

#[test]
fn promote_happy_path() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    make_staging(node.path(), "2026.10.12");
    let layout = layout_at(node.path());
    let runner =
        node111::testkit::MockRunner::new(vec![("systemctl restart 111node.service", ok_out())]);

    let report = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap();
    assert!(report.actions.contains(&HelperAction::Promoted {
        version: "2026.10.12".into()
    }));

    // releases/<new> exists with the tree, current flipped, journal pending,
    // floor advanced, request consumed, restart called.
    assert!(node.path().join("releases/2026.10.12/bin/111").exists());
    assert_eq!(current_basename(node.path()), "2026.10.12");
    let j = Journal::read(&node.path().join("state/update.json"))
        .unwrap()
        .unwrap();
    assert!(j.pending);
    assert_eq!(j.previous, "2026.10.01");
    assert_eq!(j.deadline_epoch, 1_760_000_000 + PROBATION_SECS);
    let floor = node111::floor::Floor::read(&node.path().join("state/floor.json"))
        .unwrap()
        .unwrap();
    assert_eq!(floor.highest_release, "2026.10.12");
    assert!(!node.path().join("state/update-request.json").exists());
    runner.assert_exhausted();
}

#[test]
fn tampered_staged_tarball_refused_no_flip() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    make_staging(node.path(), "2026.10.12");
    // corrupt the staged tarball (node111-writable area — root must catch it)
    let tarball = node.path().join("state/staging/2026.10.12/payload.tar.gz");
    let mut b = std::fs::read(&tarball).unwrap();
    b[10] ^= 0xFF;
    std::fs::write(&tarball, &b).unwrap();

    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    let err = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap_err();
    assert!(err.to_string().contains("sha256"), "{err}");
    assert_eq!(current_basename(node.path()), "2026.10.01");
    assert!(!node.path().join("releases/2026.10.12").exists());
    assert!(Journal::read(&node.path().join("state/update.json"))
        .unwrap()
        .is_none());
}

const MESHMUD: &[u8] = b"meshmud v1.0.0 linux/amd64 static";

fn meshmud_pin(bytes: &[u8]) -> String {
    format!(
        "\n[pkg.meshmud.target.x86_64-unknown-linux-musl]\nurl = \"https://example.invalid/meshmud\"\nsha256 = \"{}\"\nsize = {}\n",
        node111::util::hash::sha256_bytes(bytes),
        bytes.len()
    )
}

/// The helper promotes a payload whose Layer 5 assets equal the signed pins.
#[test]
fn layer5_pinned_payload_promotes() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    let tarball = common::build_payload_with(&[("bin/meshmud", MESHMUD)]);
    make_staging_with(node.path(), "2026.10.12", &tarball, &meshmud_pin(MESHMUD));
    let layout = layout_at(node.path());
    let runner =
        node111::testkit::MockRunner::new(vec![("systemctl restart 111node.service", ok_out())]);
    let report = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap();
    assert!(report.actions.contains(&HelperAction::Promoted {
        version: "2026.10.12".into()
    }));
    assert_eq!(
        std::fs::read(node.path().join("releases/2026.10.12/bin/meshmud")).unwrap(),
        MESHMUD
    );
    runner.assert_exhausted();
}

/// §19 L1 at the root helper (authoritative): a correctly signed and pinned
/// tarball whose tree disagrees with the manifest's Layer 5 pins is never
/// promoted — no release dir, no extraction debris, no flip, no journal.
#[test]
fn layer5_mismatch_refused_no_promote() {
    let tarball = common::build_payload_with(&[("bin/meshmud", MESHMUD)]);
    for (extra, needle) in [
        (String::new(), "pins no meshmud"),
        (meshmud_pin(b"another meshmud build"), "bin/meshmud size"),
    ] {
        let node = tempfile::tempdir().unwrap();
        make_release(node.path(), "2026.10.01");
        flip_to(node.path(), "2026.10.01");
        make_staging_with(node.path(), "2026.10.12", &tarball, &extra);
        let layout = layout_at(node.path());
        let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
        let err = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap_err();
        assert!(
            err.to_string().contains(needle),
            "wanted {needle:?} in: {err}"
        );
        assert_eq!(current_basename(node.path()), "2026.10.01");
        assert!(!node.path().join("releases/2026.10.12").exists());
        let debris: Vec<String> = std::fs::read_dir(node.path().join("releases"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(debris.is_empty(), "extraction debris left: {debris:?}");
        assert!(Journal::read(&node.path().join("state/update.json"))
            .unwrap()
            .is_none());
    }
}

#[test]
fn replayed_manifest_below_floor_refused() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    make_staging(node.path(), "2026.10.12");
    node111::floor::Floor {
        schema: 1,
        highest_release: "2026.10.13".into(),
        highest_manifest_date: "2026.10.13".into(),
        highest_keychain_generation: 1,
    }
    .write(&node.path().join("state/floor.json"))
    .unwrap();
    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    assert!(update_helper::run_with(&layout, &runner, 1_760_000_000).is_err());
    assert_eq!(current_basename(node.path()), "2026.10.01");
}

#[test]
fn finalize_confirms_and_prunes_to_two() {
    let node = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(node.path().join("state")).unwrap();
    make_release(node.path(), "2026.10.01");
    make_release(node.path(), "2026.10.05");
    make_release(node.path(), "2026.10.12");
    flip_to(node.path(), "2026.10.12");
    Journal {
        schema: 1,
        pending: true,
        version: "2026.10.12".into(),
        previous: "2026.10.05".into(),
        deadline_epoch: 1_760_000_600,
        health_confirmed: false,
        ..Default::default()
    }
    .write(&node.path().join("state/update.json"))
    .unwrap();
    say(node.path(), Signal::Confirmed, "2026.10.12");

    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    let report = update_helper::run_with(&layout, &runner, 1_760_000_100).unwrap();
    assert!(report
        .actions
        .iter()
        .any(|a| matches!(a, HelperAction::Finalized { .. })));
    let j = Journal::read(&node.path().join("state/update.json"))
        .unwrap()
        .unwrap();
    assert!(!j.pending);
    assert!(j.health_confirmed);
    // exactly 2 kept: current + newest other
    assert!(node.path().join("releases/2026.10.12").exists());
    assert!(node.path().join("releases/2026.10.05").exists());
    assert!(!node.path().join("releases/2026.10.01").exists());
}

#[test]
fn f2_crash_before_ready_guard_reverts() {
    let node = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(node.path().join("state")).unwrap();
    make_release(node.path(), "2026.10.01");
    make_release(node.path(), "2026.10.12");
    flip_to(node.path(), "2026.10.12");
    Journal {
        schema: 1,
        pending: true,
        version: "2026.10.12".into(),
        previous: "2026.10.01".into(),
        deadline_epoch: 1_760_000_000, // in the past at guard time
        health_confirmed: false,
        ..Default::default()
    }
    .write(&node.path().join("state/update.json"))
    .unwrap();

    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(vec![(
        "systemctl reset-failed 111node.service",
        ok_out(),
    )]);
    let report: GuardReport = update_guard::run_with(&layout, &runner, 1_760_000_600);
    assert_eq!(report.reverted.as_deref(), Some("2026.10.01"));
    assert_eq!(current_basename(node.path()), "2026.10.01");
    let j = Journal::read(&node.path().join("state/update.json"))
        .unwrap()
        .unwrap();
    assert!(!j.pending);
    runner.assert_exhausted();
}

#[test]
fn guard_leaves_open_probation_alone() {
    let node = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(node.path().join("state")).unwrap();
    make_release(node.path(), "2026.10.01");
    make_release(node.path(), "2026.10.12");
    flip_to(node.path(), "2026.10.12");
    Journal {
        schema: 1,
        pending: true,
        version: "2026.10.12".into(),
        previous: "2026.10.01".into(),
        deadline_epoch: 1_760_000_600, // still open
        health_confirmed: false,
        ..Default::default()
    }
    .write(&node.path().join("state/update.json"))
    .unwrap();
    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    let report = update_guard::run_with(&layout, &runner, 1_760_000_000);
    assert!(report.reverted.is_none());
    assert_eq!(current_basename(node.path()), "2026.10.12");
}

#[test]
fn f3_ready_but_503_helper_reverts_on_daemon_request() {
    let node = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(node.path().join("state")).unwrap();
    make_release(node.path(), "2026.10.01");
    make_release(node.path(), "2026.10.12");
    flip_to(node.path(), "2026.10.12");
    Journal {
        schema: 1,
        pending: true,
        version: "2026.10.12".into(),
        previous: "2026.10.01".into(),
        deadline_epoch: 1_760_000_600,
        health_confirmed: false,
        ..Default::default()
    }
    .write(&node.path().join("state/update.json"))
    .unwrap();
    say(node.path(), Signal::Revert, "2026.10.12");

    let layout = layout_at(node.path());
    let runner =
        node111::testkit::MockRunner::new(vec![("systemctl restart 111node.service", ok_out())]);
    let report = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap();
    assert!(report
        .actions
        .iter()
        .any(|a| matches!(a, HelperAction::Reverted { .. })));
    assert_eq!(current_basename(node.path()), "2026.10.01");
    let j = Journal::read(&node.path().join("state/update.json"))
        .unwrap()
        .unwrap();
    assert!(!j.pending);
    runner.assert_exhausted();
}

/// The daemon of `release` says `signal`.
fn say(root: &Path, signal: Signal, release: &str) {
    signal
        .send(&root.join("state"), release, "2026-10-12T00:00:00Z")
        .unwrap();
}

/// The wall clock at `epoch`, `mono_s` into the boot `boot`.
fn now(epoch: u64, boot: &str, mono_s: u64) -> Now {
    Now {
        epoch,
        awake: Some(Awake {
            boot_id: boot.into(),
            mono_s,
        }),
    }
}

const FLIP: u64 = 1_760_000_000;
const DAY: u64 = 86_400;
const N0: &str = "2026.10.01";
const N1: &str = "2026.10.12";

/// N1 on probation since `at`, N0 the release before.
fn on_probation(at: &Now) -> tempfile::TempDir {
    let node = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(node.path().join("state")).unwrap();
    make_release(node.path(), N0);
    make_release(node.path(), N1);
    flip_to(node.path(), N1);
    Journal::begin(N1, N0, at)
        .write(&node.path().join("state/update.json"))
        .unwrap();
    node
}

fn journal(node: &tempfile::TempDir) -> Journal {
    Journal::read(&node.path().join("state/update.json"))
        .unwrap()
        .unwrap()
}

/// One start of the unit at `at`: the release it leaves `current` at.
fn start(node: &tempfile::TempDir, at: Now) -> String {
    let runner = node111::testkit::MockRunner::new(vec![(
        "systemctl reset-failed 111node.service",
        ok_out(),
    )]);
    update_guard::run_with(&layout_at(node.path()), &runner, at);
    current_basename(node.path())
}

fn helper(node: &tempfile::TempDir, at: Now) -> anyhow::Result<Vec<HelperAction>> {
    let runner =
        node111::testkit::MockRunner::new(vec![("systemctl restart 111node.service", ok_out())]);
    update_helper::run_with(&layout_at(node.path()), &runner, at).map(|r| r.actions)
}

/// security.md S4: whoever answers the node's NTP steps its clock a day on before the first 60 s of
/// green are over. The daemon's word is taken all the same, and no later start goes back.
#[test]
fn health_is_confirmed_whatever_the_clock_says() {
    let node = on_probation(&now(FLIP, "a", 100));
    say(node.path(), Signal::Confirmed, N1);
    let done = helper(&node, now(FLIP + DAY, "a", 170)).unwrap();
    assert_eq!(done, [HelperAction::Finalized { version: N1.into() }]);
    let j = journal(&node);
    assert_eq!((j.pending, j.health_confirmed), (false, true));
    assert_eq!(start(&node, now(FLIP + 30 * DAY, "b", 5)), N1);
}

/// The clock stepped either way moves the end of a probation nowhere: it is 600 s of one boot.
#[test]
fn a_probation_is_not_counted_on_the_wall_clock() {
    let node = on_probation(&now(FLIP, "a", 100));
    for epoch in [FLIP + DAY, FLIP + 300 * DAY, 0] {
        assert_eq!(start(&node, now(epoch, "a", 100 + PROBATION_SECS)), N1);
    }
    assert_eq!(journal(&node).boots, 0);
    assert_eq!(start(&node, now(0, "a", 101 + PROBATION_SECS)), N0);
    assert!(!journal(&node).pending);
}

/// A time does not reach from one boot into the next: each begins the 600 s again, and a release that
/// got none of so many boots to its health goes.
#[test]
fn every_new_boot_is_counted() {
    let boot = |n: u32| format!("boot-{n}");
    let node = on_probation(&now(FLIP, "first", 5_000));
    for n in 1..PROBATION_BOOTS {
        assert_eq!(start(&node, now(FLIP + DAY, &boot(n), 9)), N1);
        // A start in the same boot is not another one, and has what is left of its seconds.
        assert_eq!(start(&node, now(0, &boot(n), 9 + PROBATION_SECS)), N1);
        assert_eq!(journal(&node).boots, n);
    }
    assert_eq!(start(&node, now(FLIP, &boot(PROBATION_BOOTS), 9)), N0);

    // Within one of them the seconds end it too.
    let node = on_probation(&now(FLIP, "first", 5_000));
    assert_eq!(start(&node, now(FLIP, "second", 9)), N1);
    assert_eq!(start(&node, now(FLIP, "second", 10 + PROBATION_SECS)), N0);
}

/// A journal an older helper wrote has only the wall clock's end: the first start that can counts from
/// itself. Where no other clock can be read, that end still holds.
#[test]
fn an_older_journal_is_counted_from_the_first_start() {
    let node = on_probation(&Now::from(FLIP));
    assert_eq!(start(&node, now(FLIP + 30 * DAY, "a", 50)), N1);
    let j = journal(&node);
    assert_eq!(
        (j.since.unwrap().mono_s, j.boots, j.deadline_epoch),
        (50, 0, FLIP + PROBATION_SECS)
    );
    assert_eq!(start(&node, now(FLIP, "a", 51 + PROBATION_SECS)), N0);

    let node = on_probation(&Now::from(FLIP));
    assert_eq!(start(&node, Now::from(FLIP + PROBATION_SECS)), N1);
    assert_eq!(start(&node, Now::from(FLIP + PROBATION_SECS + 1)), N0);
}

/// The daemon said it was green and the root helper has not taken it yet: the release has its time
/// twice, and no longer, for a helper that never runs is the end of every later update.
#[test]
fn a_green_release_is_not_reverted_while_its_word_waits() {
    let twice = 100 + PROBATION_SECS * u64::from(UNHEARD_TIMES);
    for (about, at, left) in [
        (N1, 101 + PROBATION_SECS, N1),
        (N1, twice, N1),
        (N1, twice + 1, N0),
        (N0, 101 + PROBATION_SECS, N0),
        ("", 101 + PROBATION_SECS, N0),
    ] {
        let node = on_probation(&now(FLIP, "a", 100));
        say(node.path(), Signal::Confirmed, about);
        let what = format!("about {about:?} at {at}");
        assert_eq!(start(&node, now(FLIP, "a", at)), left, "{what}");
    }
    // The same in boots, and on the wall clock where there is no other.
    let node = on_probation(&now(FLIP, "first", 100));
    say(node.path(), Signal::Confirmed, N1);
    for n in 1..PROBATION_BOOTS * UNHEARD_TIMES {
        assert_eq!(start(&node, now(FLIP, &format!("boot-{n}"), 9)), N1, "{n}");
    }
    assert_eq!(start(&node, now(FLIP, "the last", 9)), N0);
    let node = on_probation(&Now::from(FLIP));
    say(node.path(), Signal::Confirmed, N1);
    let twice = FLIP + PROBATION_SECS * u64::from(UNHEARD_TIMES);
    assert_eq!(start(&node, Now::from(twice)), N1);
    assert_eq!(start(&node, Now::from(twice + 1)), N0);

    // Red since: the word is no longer true.
    let node = on_probation(&now(FLIP, "a", 100));
    say(node.path(), Signal::Confirmed, N1);
    say(node.path(), Signal::Revert, N1);
    assert_eq!(start(&node, now(FLIP, "a", 101 + PROBATION_SECS)), N0);
    // What is no file of the daemon's says nothing, and holds nothing up.
    let node = on_probation(&now(FLIP, "a", 100));
    mkfifo(&node.path().join("state/health-confirmed.json"));
    assert_eq!(start(&node, now(FLIP, "a", 101 + PROBATION_SECS)), N0);
}

/// The helper flipped back and was cut before it closed the journal and restarted the daemon: the red
/// daemon asks again, and is heard.
#[test]
fn a_revert_that_was_cut_is_done_when_asked_again() {
    let node = on_probation(&now(FLIP, "a", 100));
    flip_to(node.path(), N0);
    say(node.path(), Signal::Confirmed, N1);
    say(node.path(), Signal::Revert, N1);
    let done = helper(&node, now(FLIP, "a", 300)).unwrap();
    let back = HelperAction::Reverted { to: N0.into() };
    assert_eq!(done, [back, HelperAction::Nothing]);
    assert!(!journal(&node).pending);
    assert_eq!(current_basename(node.path()), N0);
}

/// A directory where the daemon has to write its word is taken away, by whoever passes first.
#[test]
fn a_directory_in_the_place_of_a_signal_is_no_signal_and_goes() {
    let state = |node: &tempfile::TempDir| node.path().join("state");
    let plant = |node: &tempfile::TempDir| {
        for signal in [Signal::Confirmed, Signal::Revert] {
            std::fs::create_dir_all(state(node).join(signal.file()).join("x")).unwrap();
        }
    };
    let node = on_probation(&now(FLIP, "a", 100));
    plant(&node);
    make_staging(node.path(), "2026.10.20");
    let done = helper(&node, now(FLIP, "a", 160)).unwrap();
    let version = "2026.10.20".into();
    assert_eq!(done, [HelperAction::Promoted { version }]);
    say(node.path(), Signal::Confirmed, "2026.10.20");

    let node = on_probation(&now(FLIP, "a", 100));
    plant(&node);
    let done = helper(&node, now(FLIP, "a", 160)).unwrap();
    assert_eq!(done, [HelperAction::Nothing, HelperAction::Nothing]);
    assert!(journal(&node).open());
    say(node.path(), Signal::Confirmed, N1);
}

/// What a release said of itself neither confirms nor takes back another one.
#[test]
fn a_signal_counts_for_the_release_it_names() {
    for signal in [Signal::Confirmed, Signal::Revert] {
        for about in [N0, "", "2026.10.13"] {
            let node = on_probation(&now(FLIP, "a", 100));
            say(node.path(), signal, about);
            let done = helper(&node, now(FLIP, "a", 170)).unwrap();
            assert_eq!(done, [HelperAction::Nothing], "{signal:?} about {about:?}");
            assert_eq!(current_basename(node.path()), N1);
            assert!(journal(&node).open());
            assert!(!node.path().join("state").join(signal.file()).exists());
        }
        // One with no name at all is an older daemon's.
        let node = on_probation(&now(FLIP, "a", 100));
        std::fs::write(node.path().join("state").join(signal.file()), "{}").unwrap();
        assert_eq!(
            helper(&node, now(FLIP, "a", 170)).unwrap(),
            [HelperAction::Nothing]
        );
        assert!(journal(&node).open());
    }
}

/// The release before was green, or red, when its successor is promoted: the new one starts its own
/// probation, whatever stands in `state/`.
#[test]
fn a_promotion_forgets_what_the_release_before_said() {
    for signal in [Signal::Confirmed, Signal::Revert] {
        let node = on_probation(&now(FLIP, "a", 100));
        // Even where the old daemon names the release it does not run yet.
        say(node.path(), signal, "2026.10.20");
        make_staging(node.path(), "2026.10.20");
        let done = helper(&node, now(FLIP + 60, "a", 160)).unwrap();
        let promoted = HelperAction::Promoted {
            version: "2026.10.20".into(),
        };
        assert_eq!(done, [promoted], "{signal:?}");
        assert_eq!(
            journal(&node),
            Journal::begin("2026.10.20", N1, &now(FLIP + 60, "a", 160))
        );
    }
}

/// An update the helper refuses stays requested and is refused at every pass: the daemon's word on its
/// own release is taken all the same.
#[test]
fn a_refused_update_holds_no_signal_up() {
    for (signal, left) in [(Signal::Confirmed, N1), (Signal::Revert, N0)] {
        let node = on_probation(&now(FLIP, "a", 100));
        std::fs::write(
            node.path().join("state/update-request.json"),
            r#"{"schema":1,"version":"../x"}"#,
        )
        .unwrap();
        say(node.path(), signal, N1);
        let e = helper(&node, now(FLIP, "a", 170)).unwrap_err();
        assert!(e.to_string().contains("request refused"), "{e:#}");
        assert!(!journal(&node).pending, "{signal:?}");
        assert_eq!(current_basename(node.path()), left);
    }
}

/// The daemon's own clock is what the journal of a real flip carries.
#[test]
fn the_real_clock_does_not_go_with_the_wall_clock() {
    let at = Now::read();
    let awake = at.awake.clone().expect("this kernel tells its boot id");
    let mut j = Journal::begin(N1, N0, &at);
    assert_eq!(j.since.as_ref(), Some(&awake));
    assert!(!j.start(&Now::read()) && !j.over(&Now::read(), 1));
    let text = serde_json::to_string(&j).unwrap();
    assert_eq!(serde_json::from_str::<Journal>(&text).unwrap(), j);
}

#[test]
fn torn_current_payload_guard_flips_to_previous() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    make_release(node.path(), "2026.10.12");
    flip_to(node.path(), "2026.10.12");
    // tear the current tree (no journal — pure corruption case)
    std::fs::write(
        node.path()
            .join("releases/2026.10.12/share/kb/reticulum.md"),
        "TORN\n",
    )
    .unwrap();

    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(vec![(
        "systemctl reset-failed 111node.service",
        ok_out(),
    )]);
    let report = update_guard::run_with(&layout, &runner, 1_760_000_000);
    assert!(report.torn_payload);
    assert_eq!(report.reverted.as_deref(), Some("2026.10.01"));
    assert_eq!(current_basename(node.path()), "2026.10.01");
}

/// The journal of an update that ended stays as a tombstone. It does not switch the torn-payload check off,
/// a probation still open leaves the release alone, and a damaged release is never exchanged for another.
#[test]
fn a_torn_payload_is_found_after_an_update_too() {
    let tear = |root: &Path, version: &str| {
        let file = root.join(format!("releases/{version}/share/kb/reticulum.md"));
        std::fs::write(file, "TORN\n").unwrap();
    };
    // (pending, confirmed, N-1 torn too) -> the release the daemon starts on
    for (pending, confirmed, both, want) in [
        (false, true, false, "2026.10.01"),
        (false, false, false, "2026.10.01"),
        (true, true, false, "2026.10.01"),
        (true, false, false, "2026.10.12"),
        (false, true, true, "2026.10.12"),
    ] {
        let what = format!("pending {pending}, confirmed {confirmed}, both torn {both}");
        let node = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(node.path().join("state")).unwrap();
        make_release(node.path(), "2026.10.01");
        make_release(node.path(), "2026.10.12");
        flip_to(node.path(), "2026.10.12");
        tear(node.path(), "2026.10.12");
        if both {
            tear(node.path(), "2026.10.01");
        }
        Journal {
            schema: 1,
            pending,
            version: "2026.10.12".into(),
            previous: "2026.10.01".into(),
            deadline_epoch: 1_760_000_600,
            health_confirmed: confirmed,
            ..Default::default()
        }
        .write(&node.path().join("state/update.json"))
        .unwrap();
        let reset = ("systemctl reset-failed 111node.service", ok_out());
        let runner = node111::testkit::MockRunner::new(vec![reset]);
        let report = update_guard::run_with(&layout_at(node.path()), &runner, 1_760_000_000);
        assert_eq!(current_basename(node.path()), want, "{what}");
        assert_eq!(report.torn_payload, !pending || confirmed, "{what}");
        assert_eq!(report.reverted.is_some(), want == "2026.10.01", "{what}");
    }
}

#[test]
fn idempotent_same_version_request_is_nothing() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.12");
    flip_to(node.path(), "2026.10.12");
    make_staging(node.path(), "2026.10.12");
    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    let report = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap();
    assert!(report.actions.contains(&HelperAction::Nothing));
    assert!(!node.path().join("state/update-request.json").exists());
    assert!(Journal::read(&node.path().join("state/update.json"))
        .unwrap()
        .is_none());
}

#[test]
fn production_entry_shape_compiles() {
    // Smoke: the production entry exists with the right type (not run — needs root).
    let _f: fn() -> anyhow::Result<()> = update_helper::run;
    let _g: fn() -> anyhow::Result<()> = update_guard::run;
    let _r = SystemRunner;
}

// --- Layer 7 L3: §9.5 T3 at the root helper, and the `--from` bundle (I14) ---

/// Nothing moved: `current` still names `installed`, no `releases/<version>`, no
/// extraction debris, no journal, no floor written, no restart asked.
fn assert_nothing_flipped(root: &Path, installed: &str, version: &str) {
    if installed.is_empty() {
        assert!(std::fs::symlink_metadata(root.join("current")).is_err());
    } else {
        assert_eq!(current_basename(root), installed);
    }
    assert!(!root.join("releases").join(version).exists());
    if let Ok(rd) = std::fs::read_dir(root.join("releases")) {
        let debris: Vec<String> = rd
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(debris.is_empty(), "extraction debris left: {debris:?}");
    }
    assert!(Journal::read(&root.join("state/update.json"))
        .unwrap()
        .is_none());
    assert!(!root.join("state/floor.json").exists(), "floor written");
}

/// T3: installed 2026.10.01, the signed 2026.10.12 needs at least 2026.10.05 ⇒
/// refused before the tarball is read; nothing flips; the request is left.
#[test]
fn t3_min_upgrade_from_above_installed_refused_flips_nothing() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    make_staging_min(
        node.path(),
        "2026.10.12",
        "2026.10.05",
        &common::build_payload(),
        "",
    );
    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    let err = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("min-upgrade-from 2026.10.05"), "{msg}");
    assert!(msg.contains("2026.10.01"), "{msg}");
    assert_nothing_flipped(node.path(), "2026.10.01", "2026.10.12");
    assert!(node.path().join("state/update-request.json").exists());
    assert!(runner.calls().is_empty(), "{:?}", runner.calls());
}

/// T3 is checked before the tarball: a refused manifest is refused even when its
/// staged tarball is also corrupt (the T3 reason, not the sha256 one).
#[test]
fn t3_refusal_precedes_the_tarball() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    make_staging_min(
        node.path(),
        "2026.10.12",
        "2026.10.12",
        &common::build_payload(),
        "",
    );
    std::fs::remove_file(node.path().join("state/staging/2026.10.12/payload.tar.gz")).unwrap();
    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    let err = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap_err();
    assert!(format!("{err:#}").contains("min-upgrade-from"), "{err:#}");
    assert_nothing_flipped(node.path(), "2026.10.01", "2026.10.12");
}

/// T3 boundary: `min-upgrade-from` equal to the installed release promotes
/// (as the installer's gate, `install/stage.rs` `version_gate`).
#[test]
fn t3_min_upgrade_from_equal_to_installed_promotes() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.05");
    flip_to(node.path(), "2026.10.05");
    make_staging_min(
        node.path(),
        "2026.10.12",
        "2026.10.05",
        &common::build_payload(),
        "",
    );
    let layout = layout_at(node.path());
    let runner =
        node111::testkit::MockRunner::new(vec![("systemctl restart 111node.service", ok_out())]);
    let report = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap();
    assert!(report.actions.contains(&HelperAction::Promoted {
        version: "2026.10.12".into()
    }));
    assert_eq!(current_basename(node.path()), "2026.10.12");
    runner.assert_exhausted();
}

/// T3 fails closed: no readable installed release (no `current`, or a basename
/// that is not a calver) ⇒ refused, nothing flipped.
#[test]
fn t3_unknown_installed_release_refused() {
    // No `current` link at all.
    let node = tempfile::tempdir().unwrap();
    make_staging(node.path(), "2026.10.12");
    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    let err = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap_err();
    assert!(
        format!("{err:#}").contains("installed release unknown"),
        "{err:#}"
    );
    assert_nothing_flipped(node.path(), "", "2026.10.12");

    // `current` names a directory that is not a calver.
    let node = tempfile::tempdir().unwrap();
    let odd = node.path().join("releases/not-a-calver");
    std::fs::create_dir_all(&odd).unwrap();
    std::os::unix::fs::symlink(&odd, node.path().join("current")).unwrap();
    make_staging(node.path(), "2026.10.12");
    let layout = layout_at(node.path());
    let err = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap_err();
    assert!(
        format!("{err:#}").contains("installed release unknown"),
        "{err:#}"
    );
    assert_nothing_flipped(node.path(), "not-a-calver", "2026.10.12");
    assert!(runner.calls().is_empty());
}

/// A bundle staged as `111 update --from <dir>` stages it (§9.2): the daemon's own
/// staging functions, a LAN `http://` `payload.url` (§9.5 T6), the staged `tree/`
/// beside it, the request file from `write_update_request`. Returns the staged
/// directory.
fn make_from_staging(root: &Path, version: &str, min: &str, tarball: &[u8]) -> PathBuf {
    use node111::daemon::updater::{fetch, stage};
    let state = root.join("state");
    let release: node111::calver::Calver = version.parse().unwrap();
    let manifest = manifest_text(
        version,
        min,
        "http://192.168.1.10:8111/origin/v1/blob/payload",
        tarball,
        "",
    );
    let pin = node111::manifest::PinnedArtifact {
        name: "x86_64-unknown-linux-musl".into(),
        url: "http://192.168.1.10:8111/origin/v1/blob/payload".into(),
        sha256: node111::util::hash::sha256_bytes(tarball),
        size: tarball.len() as u64,
    };
    let staged = stage::stage_payload(tarball, &pin, &state.join("staging"), &release).unwrap();
    let manifest_path = staged.join(fetch::MANIFEST_NAME);
    std::fs::write(&manifest_path, &manifest).unwrap();
    common::sign_file(&common::minisign_fixture_key(), &manifest_path);
    assert!(staged.join(fetch::SIGNATURE_NAME).is_file());
    stage::write_update_request(
        &state,
        &release,
        &node111::util::hash::sha256_bytes(manifest.as_bytes()),
        &staged,
    )
    .unwrap();
    staged
}

/// I14: a `--from` bundle that passes every check is promoted and flipped by the
/// helper; the staged `tree/` (daemon-writable, a hint only) is never what gets
/// promoted — the helper extracts the tarball itself.
#[test]
fn from_staged_bundle_promotes_from_its_own_extraction() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    let staged = make_from_staging(
        node.path(),
        "2026.10.12",
        "2026.10.01",
        &common::build_payload(),
    );
    // Plant a doctored file in the staged tree: it must not reach releases/.
    std::fs::write(staged.join("tree/share/kb/reticulum.md"), "PLANTED\n").unwrap();
    let layout = layout_at(node.path());
    let runner =
        node111::testkit::MockRunner::new(vec![("systemctl restart 111node.service", ok_out())]);
    let report = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap();
    assert!(report.actions.contains(&HelperAction::Promoted {
        version: "2026.10.12".into()
    }));
    assert_eq!(current_basename(node.path()), "2026.10.12");
    let kb = std::fs::read_to_string(
        node.path()
            .join("releases/2026.10.12/share/kb/reticulum.md"),
    )
    .unwrap();
    assert_ne!(kb, "PLANTED\n");
    assert!(!node.path().join("state/update-request.json").exists());
    runner.assert_exhausted();
}

/// I14: a `--from` bundle meets the same refusals as an internet one: T3, a
/// tampered tarball, a manifest signed by another key, a replay below the floor.
#[test]
fn from_staged_bundle_checked_exactly_as_an_internet_one() {
    // T3.
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    make_from_staging(
        node.path(),
        "2026.10.12",
        "2026.10.05",
        &common::build_payload(),
    );
    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    let err = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap_err();
    assert!(format!("{err:#}").contains("min-upgrade-from"), "{err:#}");
    assert_nothing_flipped(node.path(), "2026.10.01", "2026.10.12");

    // A tampered tarball.
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    let staged = make_from_staging(
        node.path(),
        "2026.10.12",
        "2026.10.01",
        &common::build_payload(),
    );
    let tar = staged.join("payload.tar.gz");
    let mut b = std::fs::read(&tar).unwrap();
    b[10] ^= 0xFF;
    std::fs::write(&tar, &b).unwrap();
    let layout = layout_at(node.path());
    let err = update_helper::run_with(&layout, &runner, 1_760_000_000).unwrap_err();
    assert!(format!("{err:#}").contains("sha256"), "{err:#}");
    assert_nothing_flipped(node.path(), "2026.10.01", "2026.10.12");

    // Signed by a key the keychain walk never reaches.
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    let staged = make_from_staging(
        node.path(),
        "2026.10.12",
        "2026.10.01",
        &common::build_payload(),
    );
    common::sign_file(
        &common::minisign_other_key(),
        &staged.join("channel-111-stable.toml"),
    );
    let layout = layout_at(node.path());
    assert!(update_helper::run_with(&layout, &runner, 1_760_000_000).is_err());
    assert_nothing_flipped(node.path(), "2026.10.01", "2026.10.12");

    // A replay at/below the floor.
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    make_from_staging(
        node.path(),
        "2026.10.12",
        "2026.10.01",
        &common::build_payload(),
    );
    let floor = node111::floor::Floor {
        schema: 1,
        highest_release: "2026.10.13".into(),
        highest_manifest_date: "2026.10.13".into(),
        highest_keychain_generation: 0,
    };
    floor.write(&node.path().join("state/floor.json")).unwrap();
    let layout = layout_at(node.path());
    assert!(update_helper::run_with(&layout, &runner, 1_760_000_000).is_err());
    assert_eq!(current_basename(node.path()), "2026.10.01");
    assert!(!node.path().join("releases/2026.10.12").exists());
    assert_eq!(
        node111::floor::Floor::read(&node.path().join("state/floor.json"))
            .unwrap()
            .unwrap(),
        floor
    );
    assert!(runner.calls().is_empty(), "{:?}", runner.calls());
}

/// A uid that is neither root nor whoever runs the tests: `node111` in the tests below.
const NODE: u32 = 54321;

/// What is planted in the node root, and what it is called.
type Shape = (&'static str, fn(&Path));

fn is_root() -> bool {
    // SAFETY: geteuid(2) cannot fail and touches no memory.
    unsafe { libc::geteuid() == 0 }
}

/// A journal whose probation is over at [`PAST`], reverting to `previous`.
fn expired_journal(root: &Path, previous: &str) -> PathBuf {
    let path = root.join("state/update.json");
    Journal {
        schema: 1,
        pending: true,
        version: "2026.10.12".into(),
        previous: previous.into(),
        deadline_epoch: PAST - 600,
        health_confirmed: false,
        ..Default::default()
    }
    .write(&path)
    .unwrap();
    path
}

const PAST: u64 = 1_760_000_600;

/// Lab finding 2: `flip_current` joined whatever a journal said under `releases/`, so a journal
/// `node111` wrote pointed root's binary anywhere. It takes the name of a release and a directory only
/// root can write, and nothing else moves `current`.
#[test]
fn current_flips_only_to_a_release_of_roots() {
    let node = tempfile::tempdir().unwrap();
    let root = node.path();
    make_release(root, "2026.10.01");
    make_release(root, "2026.10.12");
    flip_to(root, "2026.10.12");
    let layout = layout_at(root);
    let elsewhere = make_release(&root.join("state"), "2026.10.05");
    std::os::unix::fs::symlink(&elsewhere, root.join("releases/2026.10.05")).unwrap();
    // parses, but is not how a release is written: a directory of that name is not a release
    std::fs::create_dir(root.join("releases/2026.9.1")).unwrap();
    let state = "../state/releases/2026.10.05";
    for bad in [
        "",
        ".",
        "..",
        "/tmp",
        state,
        "2026.9.1",
        "2026.10.01/",
        "2026.10.02",
        "2026.10.05",
    ] {
        let e = update_helper::flip_current(&layout, bad).unwrap_err();
        assert_eq!(current_basename(root), "2026.10.12", "{bad:?}: {e:#}");
    }
    if is_root() {
        use std::os::unix::fs::PermissionsExt;
        let release = root.join("releases/2026.10.01");
        for part in ["", "bin", "bin/111", "share/kb/reticulum.md"] {
            let part = release.join(part);
            std::os::unix::fs::chown(&part, Some(NODE), None).unwrap();
            assert!(
                update_helper::flip_current(&layout, "2026.10.01").is_err(),
                "{part:?}"
            );
            std::os::unix::fs::chown(&part, Some(0), None).unwrap();
            let mode = std::fs::metadata(&part).unwrap().permissions();
            let open = std::fs::Permissions::from_mode(mode.mode() | 0o020);
            std::fs::set_permissions(&part, open).unwrap();
            assert!(
                update_helper::flip_current(&layout, "2026.10.01").is_err(),
                "{part:?}"
            );
            std::fs::set_permissions(&part, mode).unwrap();
        }
        std::os::unix::fs::chown(root.join("releases"), Some(NODE), None).unwrap();
        assert!(update_helper::flip_current(&layout, "2026.10.01").is_err());
        std::os::unix::fs::chown(root.join("releases"), Some(0), None).unwrap();
        assert_eq!(current_basename(root), "2026.10.12");
    }
    update_helper::flip_current(&layout, "2026.10.01").unwrap();
    assert_eq!(current_basename(root), "2026.10.01");
}

/// Review of lab finding 1: `node111` makes entries in the node root, so it can hold the temporary name a
/// flip would take. Neither the helper's flip nor the guard's revert depends on one name.
#[test]
fn a_name_held_in_the_node_root_never_stops_a_flip() {
    let node = tempfile::tempdir().unwrap();
    let root = node.path();
    make_release(root, "2026.10.01");
    make_release(root, "2026.10.12");
    flip_to(root, "2026.10.12");
    let layout = layout_at(root);
    let pid = std::process::id();
    for held in [
        format!(".current.tmp-{pid}"),
        format!(".current.tmp-{pid}-0"),
        format!(".current.tmp-{pid}-1"),
    ] {
        std::fs::create_dir_all(root.join(held).join("x")).unwrap();
    }
    update_helper::flip_current(&layout, "2026.10.01").unwrap();
    assert_eq!(current_basename(root), "2026.10.01");
    let links = std::fs::read_dir(root)
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_type().unwrap().is_symlink());
    assert_eq!(links.count(), 1, "`current` alone: no temporary link stays");
}

/// Lab finding 2: whatever is in the journal's place, the guard succeeds (a failed `ExecStartPre=`
/// keeps the daemon down) and leaves `current` on the release it names; a journal it refuses is gone.
#[test]
fn a_bad_journal_reverts_nothing_and_never_stops_the_daemon() {
    let shapes: [Shape; 6] = [
        ("a path", |root| {
            expired_journal(root, "../../../tmp");
        }),
        ("a release that is gone", |root| {
            expired_journal(root, "2026.10.02");
        }),
        ("corrupt", |root| {
            std::fs::write(root.join("state/update.json"), "{").unwrap()
        }),
        ("too long", |root| {
            std::fs::write(root.join("state/update.json"), vec![b' '; 1 << 20]).unwrap()
        }),
        ("a directory", |root| {
            std::fs::create_dir_all(root.join("state/update.json/x")).unwrap()
        }),
        ("node111's", |root| {
            let path = expired_journal(root, "2026.10.01");
            if is_root() {
                std::os::unix::fs::chown(path, Some(NODE), Some(NODE)).unwrap();
            } else {
                std::fs::write(path, "{").unwrap(); // one uid owns the tree: nothing to tell apart
            }
        }),
    ];
    for (n, (what, plant)) in shapes.into_iter().enumerate() {
        let node = tempfile::tempdir().unwrap();
        make_release(node.path(), "2026.10.01");
        make_release(node.path(), "2026.10.12");
        flip_to(node.path(), "2026.10.12");
        let layout = layout_at(node.path());
        plant(node.path());
        let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
        let report = update_guard::run_with(&layout, &runner, PAST);
        assert!(report.reverted.is_none(), "{what}");
        assert_eq!(current_basename(node.path()), "2026.10.12", "{what}");
        let left = std::fs::symlink_metadata(node.path().join("state/update.json")).is_ok();
        assert_eq!(
            left,
            n < 2,
            "{what}: root's own journal stays, any other is dropped"
        );
    }
}

/// Lab finding 2: the torn-payload flip took the last name of `releases/` in string order, whatever it
/// was. It takes the newest release; pruning keeps the newest two and is not fooled either.
#[test]
fn a_planted_name_in_releases_is_never_the_previous_one() {
    let node = tempfile::tempdir().unwrap();
    let root = node.path();
    for version in ["2026.10.01", "2026.10.02", "2026.10.12"] {
        make_release(root, version);
    }
    flip_to(root, "2026.10.12");
    let layout = layout_at(root);
    for name in ["zzz", "2027.1.1", ".2026.10.12.tmp-1"] {
        std::fs::create_dir(root.join("releases").join(name)).unwrap();
    }
    std::os::unix::fs::symlink("/tmp", root.join("releases/2027.02.02")).unwrap();
    std::fs::write(
        root.join("releases/2026.10.12/share/kb/reticulum.md"),
        "TORN\n",
    )
    .unwrap();
    let reset = ("systemctl reset-failed 111node.service", ok_out());
    let runner = node111::testkit::MockRunner::new(vec![reset]);
    let report = update_guard::run_with(&layout, &runner, PAST);
    assert_eq!(report.reverted.as_deref(), Some("2026.10.02"));

    let mut removed = update_helper::prune_releases(&layout, 2, None).unwrap();
    removed.sort();
    assert_eq!(removed, ["2026.10.01", "2027.02.02"]);
    assert!(Path::new("/tmp").is_dir());
    assert!(
        root.join("releases/2026.10.12").exists(),
        "the two newest stay"
    );
}

/// Lab finding 2: a floor `node111` planted is no floor: the helper refuses and flips nothing.
#[test]
fn a_floor_that_is_not_roots_refuses_the_update() {
    if !is_root() {
        eprintln!("skipped: chown needs root");
        return;
    }
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.01");
    flip_to(node.path(), "2026.10.01");
    make_staging(node.path(), "2026.10.12");
    let floor = node.path().join("state/floor.json");
    node111::floor::Floor::initial().write(&floor).unwrap();
    std::os::unix::fs::chown(&floor, Some(NODE), None).unwrap();
    let layout = layout_at(node.path());
    let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
    let e = update_helper::run_with(&layout, &runner, PAST).unwrap_err();
    assert!(format!("{e:#}").contains("only root can write"), "{e:#}");
    assert_eq!(current_basename(node.path()), "2026.10.01");
    assert!(!node.path().join("releases/2026.10.12").exists());
}

fn mkfifo(path: &Path) {
    let _ = std::fs::remove_file(path);
    let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
}

/// Lab finding 4: the request and the bundle are `node111`'s. Whatever it puts there, root reads a
/// bounded regular file under `state/staging/<version>/` or refuses, without waiting (a FIFO in the
/// place of any of them hung the helper) and without following a link.
#[test]
fn the_helper_reads_only_a_bounded_bundle_under_staging() {
    const BUNDLE: &str = "state/staging/2026.10.12";
    fn grow(path: PathBuf) {
        let f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        f.set_len(8 << 30).unwrap(); // sparse: read whole, it would not fit in memory
    }
    let shapes: [Shape; 10] = [
        ("request refused", |r| {
            mkfifo(&r.join("state/update-request.json"))
        }),
        ("request refused", |r| {
            grow(r.join("state/update-request.json"))
        }),
        ("request refused", |r| {
            let moved = r.join("bundle");
            std::fs::rename(r.join(BUNDLE), &moved).unwrap();
            let req = r.join("state/update-request.json");
            let text = std::fs::read_to_string(&req).unwrap();
            let (from, to) = (r.join(BUNDLE), moved);
            let text = text.replace(from.to_str().unwrap(), to.to_str().unwrap());
            std::fs::write(req, text).unwrap();
        }),
        ("2026.10.12 unreadable", |r| {
            std::fs::rename(r.join(BUNDLE), r.join("bundle")).unwrap();
            std::os::unix::fs::symlink(r.join("bundle"), r.join(BUNDLE)).unwrap();
        }),
        ("state/staging unreadable", |r| {
            std::fs::rename(r.join("state/staging"), r.join("s")).unwrap();
            std::os::unix::fs::symlink(r.join("s"), r.join("state/staging")).unwrap();
        }),
        ("staged channel-111-stable.toml", |r| {
            mkfifo(&r.join(BUNDLE).join("channel-111-stable.toml"))
        }),
        ("staged channel-111-stable.toml", |r| {
            grow(r.join(BUNDLE).join("channel-111-stable.toml"))
        }),
        ("staged channel-111-stable.toml.minisig", |r| {
            grow(r.join(BUNDLE).join("channel-111-stable.toml.minisig"))
        }),
        ("staged payload.tar.gz", |r| {
            mkfifo(&r.join(BUNDLE).join("payload.tar.gz"))
        }),
        ("staged payload.tar.gz", |r| {
            grow(r.join(BUNDLE).join("payload.tar.gz"))
        }),
    ];
    for (n, (says, plant)) in shapes.into_iter().enumerate() {
        let node = tempfile::tempdir().unwrap();
        make_release(node.path(), "2026.10.01");
        flip_to(node.path(), "2026.10.01");
        make_staging(node.path(), "2026.10.12");
        let layout = layout_at(node.path());
        plant(node.path());
        let runner = node111::testkit::MockRunner::new(Vec::<(String, Output)>::new());
        let e = update_helper::run_with(&layout, &runner, PAST).unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains(says), "{n}: {e}");
        assert_nothing_flipped(node.path(), "2026.10.01", "2026.10.12");
    }
}

/// The helper raises the same floor: a respin `.10` is above `.2`, though not as text.
#[test]
fn the_helper_raises_the_floor_by_calver() {
    let node = tempfile::tempdir().unwrap();
    make_release(node.path(), "2026.10.12.2");
    flip_to(node.path(), "2026.10.12.2");
    make_staging(node.path(), "2026.10.12.10");
    let path = node.path().join("state/floor.json");
    let floor = node111::floor::Floor {
        schema: 1,
        highest_release: "2026.10.12.2".into(),
        highest_manifest_date: "2026.10.12.2".into(),
        highest_keychain_generation: 0,
    };
    floor.write(&path).unwrap();
    let runner =
        node111::testkit::MockRunner::new(vec![("systemctl restart 111node.service", ok_out())]);
    update_helper::run_with(&layout_at(node.path()), &runner, PAST).unwrap();
    let raised = node111::floor::Floor::read(&path).unwrap().unwrap();
    assert_eq!(raised.highest_release, "2026.10.12.10");
    assert_eq!(raised.highest_manifest_date, "2026.10.12.10");
}
