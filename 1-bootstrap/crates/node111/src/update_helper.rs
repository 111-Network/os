//! `111 update-helper` — root oneshot (via 111node-update.path/service). The ONLY
//! actor that promotes staged payloads into `releases/`, flips `current`, and writes
//! the probation journal + monotonic floor. Re-verifies manifest minisig + tarball
//! pin, and promotes a tree IT extracted itself — the daemon's staged tree is only
//! a hint; node111→root trust never flows through daemon-writable content (D12).
//! What it reads there is a regular file of bounded size under `state/staging/<ver>/`,
//! opened without following a link or waiting on a FIFO (`util::fs::read_regular`).
//! The extracted tree is checked against its own `share/payload.manifest` and then
//! against the manifest's Layer 5 pins (`ChannelManifest::verify_layer5_tree`).
//!
//! **T3 (Layer 7 §9.5).** Before it reads the tarball the helper refuses a
//! manifest whose `min-upgrade-from` is above the installed release (the
//! basename of `current`), and an install whose release it cannot read, and
//! flips nothing: the request stays, no release is promoted, no journal or
//! floor is written ([`check_min_upgrade_from`]). The installer's own gate
//! (`install/stage.rs` `version_gate`) is unchanged.
//!
//! **Origin-blind (Layer 7 §9.2, §9.5 T6; I14).** The request file names only a
//! version and a staging bundle; a bundle `111 update --from` staged from a
//! directory or a typed URL passes the very same chain as one the daemon fetched
//! from an internet base (minisign under the keychain walk, channel, floor,
//! T3, the tarball pin, the tree check, the Layer 5 pins). The helper reads no
//! field naming an origin and has no path that trusts one. It stays a oneshot
//! (111node-update.path → .service): no process, timer or listener is added.
//!
//! **Its passes do not wait on each other.** An update it refuses stays requested, so every later pass
//! refuses it again: the daemon's word on its own health is taken all the same ([`run_with`]). It counts
//! for the release the journal and `current` name and no other (`on_probation`), and no clock can make it too late
//! (`probation.rs`): a release that is healthy and not confirmed is rolled back, stores and all, at
//! some later start.

use crate::calver::Calver;
use crate::daemon::updater::stage::safe_unpack;
use crate::daemon::updater::MANIFEST_PUBKEY;
use crate::daemon::DaemonLayout;
use crate::floor::Floor;
use crate::install::layout;
use crate::manifest::{ChannelManifest, MANIFEST_MAX_BYTES, SIGNATURE_MAX_BYTES};
use crate::probation::{Journal, Now, Signal};
use crate::util::fs::{fd_path, open_dir_nofollow, read_regular};
use crate::util::run::Runner;
use anyhow::Context;
use std::path::{Path, PathBuf};
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperAction {
    Promoted { version: String },
    Reverted { to: String },
    Finalized { version: String },
    Nothing,
}

#[derive(Debug, Default)]
pub struct HelperReport {
    pub actions: Vec<HelperAction>,
}

/// Current release calver (basename of the `current` symlink), if any.
pub fn current_version(layout: &DaemonLayout) -> Option<String> {
    std::fs::read_link(layout.current_release())
        .ok()?
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

/// `name` is a calver as this program writes it: one component of `releases/`, never a path.
fn canonical(name: &str) -> Option<Calver> {
    Calver::from_str(name)
        .ok()
        .filter(|v| v.to_string() == name)
}

/// The directory `current` may point at for `version`: `releases/<calver>`, a real directory, and as
/// root one that only root can write, down to its last file (root runs `current/bin/111`). An ordinary
/// user (Termux, a test run) owns the whole tree: there the owner is not asked for.
pub fn flip_target(layout: &DaemonLayout, version: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        canonical(version).is_some(),
        "{version:?} is not the name of a release"
    );
    let releases = layout.root.join("releases");
    let target = releases.join(version);
    let roots = std::fs::symlink_metadata(&releases)
        .is_ok_and(|m| m.is_dir() && layout::only_root_writes(&m));
    anyhow::ensure!(
        roots && layout::only_root_writes_tree(&target),
        "flip target missing, or not a directory only root can write: {}",
        target.display()
    );
    Ok(target)
}

/// The releases [`flip_current`] takes, newest first.
pub fn flippable(layout: &DaemonLayout) -> Vec<Calver> {
    let mut found: Vec<Calver> = release_names(layout)
        .into_iter()
        .filter(|v| flip_target(layout, &v.to_string()).is_ok())
        .collect();
    found.sort();
    found.reverse();
    found
}

/// Every entry of `releases/` with the name of a release.
fn release_names(layout: &DaemonLayout) -> Vec<Calver> {
    std::fs::read_dir(layout.root.join("releases"))
        .map(|rd| {
            rd.filter_map(|e| canonical(&e.ok()?.file_name().to_string_lossy()))
                .collect()
        })
        .unwrap_or_default()
}

/// Atomically flip `current` → releases/<version> (tmp symlink + rename). Refuses anything but a
/// release directory of root's ([`flip_target`]): `version` may come from a file.
pub fn flip_current(layout: &DaemonLayout, version: &str) -> anyhow::Result<()> {
    let target = flip_target(layout, version)?;
    crate::util::fs::replace_symlink(&target, &layout.current_release())
}

/// Prune `releases/` to exactly `keep` entries, newest calvers first; `current`
/// (and `protect`, e.g. an open probation's revert target) are never removed. Only a release
/// `current` could be flipped to counts as one kept.
pub fn prune_releases(
    layout: &DaemonLayout,
    keep: usize,
    protect: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    let releases_dir = layout.root.join("releases");
    let current = current_version(layout);
    let mut retained: Vec<String> = Vec::new();
    if let Some(c) = &current {
        retained.push(c.clone());
    }
    if let Some(p) = protect {
        if !retained.iter().any(|r| r == p) {
            retained.push(p.to_string());
        }
    }
    for v in &flippable(layout) {
        if retained.len() >= keep.max(1) {
            break;
        }
        let vs = v.to_string();
        if !retained.contains(&vs) {
            retained.push(vs);
        }
    }

    let mut removed = Vec::new();
    for v in release_names(layout) {
        let vs = v.to_string();
        if !retained.contains(&vs) {
            layout::discard(&releases_dir.join(&vs))?;
            removed.push(vs);
        }
    }
    Ok(removed)
}

/// Longest request file the daemon may leave (a version, two hashes' worth of text and a path).
const REQUEST_MAX: u64 = 8 * 1024;

/// A request `node111` left in `state/`, if any.
fn read_request(path: &Path) -> anyhow::Result<Option<serde_json::Value>> {
    match read_regular(path, REQUEST_MAX) {
        Ok((b, _)) => Ok(Some(serde_json::from_slice(&b)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("request refused: {}", path.display())),
    }
}

fn consume(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// §9.5 T3: refuse a manifest whose `min-upgrade-from` is above the installed
/// release. An installed release the helper cannot read (no `current` link, or a
/// basename that is not a calver) is refused too: fail closed, since the helper
/// only ever runs on an installed node (the installer flips `current` first).
/// Equal passes, as in the installer's gate.
pub fn check_min_upgrade_from(
    installed: Option<Calver>,
    manifest: &ChannelManifest,
) -> anyhow::Result<()> {
    let installed = installed.ok_or_else(|| {
        anyhow::anyhow!(
            "installed release unknown (no readable `current` link): refusing to check \
             min-upgrade-from {} — nothing flipped",
            manifest.min_upgrade_from()
        )
    })?;
    anyhow::ensure!(
        installed >= manifest.min_upgrade_from(),
        "installed release {installed} is below min-upgrade-from {} of release {}: \
         refusing the update, nothing flipped — reinstall from a fresh shim",
        manifest.min_upgrade_from(),
        manifest.release()
    );
    Ok(())
}

/// Handle one update-request: re-verify (minisign, channel, floor) → T3 →
/// tarball pin → extract and tree-check → promote → journal → floor → flip →
/// restart. Errors leave the running version untouched.
fn handle_update_request(
    layout: &DaemonLayout,
    runner: &dyn Runner,
    now: &Now,
    report: &mut HelperReport,
) -> anyhow::Result<()> {
    let req_path = layout.state_dir().join("update-request.json");
    let Some(req) = read_request(&req_path)? else {
        return Ok(());
    };
    let version = req["version"].as_str().unwrap_or("").to_string();
    // Every producer (the daemon's check, `111 update --from`) stages into `state/staging/<version>/`:
    // root reads there and nowhere else, and follows no link on the way.
    let staging = layout.state_dir().join("staging");
    anyhow::ensure!(
        canonical(&version).is_some()
            && Path::new(req["staged_path"].as_str().unwrap_or("")) == staging.join(&version),
        "request refused: it does not name state/staging/<version>"
    );
    let staging = open_dir_nofollow(&staging).context("state/staging unreadable")?;
    let bundle = open_dir_nofollow(&fd_path(&staging).join(&version))
        .with_context(|| format!("state/staging/{version} unreadable"))?;
    let staged = |name: &str, max: u64| {
        read_regular(&fd_path(&bundle).join(name), max)
            .map(|(bytes, _)| bytes)
            .with_context(|| format!("staged {name} unreadable"))
    };

    // 1. Re-verify the signed manifest from the staging bundle.
    let manifest_bytes = staged("channel-111-stable.toml", MANIFEST_MAX_BYTES as u64)?;
    let sig = staged(
        "channel-111-stable.toml.minisig",
        SIGNATURE_MAX_BYTES as u64,
    )?;
    let sig = String::from_utf8(sig).context("staged minisig is not text")?;
    let floor = Floor::read(&layout.state_dir().join("floor.json"))?.unwrap_or_else(Floor::initial);
    let manifest =
        ChannelManifest::parse_verified(&manifest_bytes, &sig, MANIFEST_PUBKEY.trim(), &floor)?;
    anyhow::ensure!(
        manifest.release().to_string() == version,
        "request version {version} != manifest release {}",
        manifest.release()
    );

    // 2. Idempotency: already running this (or newer).
    let installed = current_version(layout).and_then(|c| Calver::from_str(&c).ok());
    if let Some(cur_cv) = installed {
        if manifest.release() <= cur_cv {
            consume(&req_path);
            report.actions.push(HelperAction::Nothing);
            return Ok(());
        }
    }

    // 2b. T3 (Layer 7 §9.5): never upgrade from below `min-upgrade-from`.
    check_min_upgrade_from(installed, &manifest)?;

    // 3. Re-hash the raw tarball against the manifest pin, then extract OURSELVES.
    let payload_pin = manifest
        .payload_for(crate::daemon::updater::fetch::TARGET_TRIPLE)
        .ok_or_else(|| anyhow::anyhow!("manifest ships no payload for this target"))?;
    let tarball = staged("payload.tar.gz", payload_pin.size)?;
    anyhow::ensure!(
        tarball.len() as u64 == payload_pin.size,
        "staged tarball size mismatch"
    );
    let got_sha = crate::util::hash::sha256_bytes(&tarball);
    anyhow::ensure!(
        got_sha == payload_pin.sha256,
        "staged tarball sha256 mismatch"
    );

    let releases_dir = layout.root.join("releases");
    std::fs::create_dir_all(&releases_dir)?;
    let tmp = releases_dir.join(format!(".{version}.tmp-{}", std::process::id()));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    std::fs::create_dir(&tmp)?;
    let extract_result = (|| -> anyhow::Result<()> {
        safe_unpack(&tarball, &tmp)?;
        crate::daemon::updater::stage::verify_tree(&tmp)?;
        // Layer 5 (os/5-messaging/README.md §19 L1): bin/meshmud, panels/<bundle>/ and
        // the presence lock must equal the signed manifest's pins, and nothing unpinned
        // rides along. This is the authoritative check — on the tree WE extracted.
        manifest.verify_layer5_tree(&tmp, crate::daemon::updater::fetch::TARGET_TRIPLE)?;
        Ok(())
    })();
    if let Err(e) = extract_result {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let dest = releases_dir.join(&version);
    crate::util::fs::replace_dir(&tmp, &dest)?;

    // 4. Journal BEFORE the flip (the actor that survives the restart). What the release before said
    //    of an earlier probation ends with it.
    let previous = current_version(layout).unwrap_or_default();
    for signal in [Signal::Confirmed, Signal::Revert] {
        signal.take(&layout.state_dir());
    }
    Journal::begin(&version, &previous, now).write(&layout.state_dir().join("update.json"))?;

    // 5. Advance the monotonic floor (root-written).
    Floor::raise(&layout.state_dir().join("floor.json"), &manifest)?;

    // 6. Flip + restart.
    flip_current(layout, &version)?;
    runner.run("systemctl", &["restart", "111node.service"])?;

    consume(&req_path);
    report.actions.push(HelperAction::Promoted { version });
    Ok(())
}

/// The open probation the standing `signal` is about: of the release `current` names, or, for a revert
/// that was cut after its flip, the one it goes back to.
fn on_probation(layout: &DaemonLayout, signal: Signal) -> anyhow::Result<Option<Journal>> {
    let state = layout.state_dir();
    let running = current_version(layout).unwrap_or_default();
    Ok(Journal::read(&state.join("update.json"))?.filter(|j| {
        j.pending
            && signal.says(&state, &j.version)
            && (running == j.version || signal == Signal::Revert && running == j.previous)
    }))
}

/// READY-but-503 revert: the daemon asked for a rollback of its own release.
fn handle_revert_request(
    layout: &DaemonLayout,
    runner: &dyn Runner,
    report: &mut HelperReport,
) -> anyhow::Result<()> {
    let state = layout.state_dir();
    if !Signal::Revert.stands(&state) {
        return Ok(());
    }
    let about = on_probation(layout, Signal::Revert);
    // First: the daemon asks again every minute, as long as it runs and is red.
    Signal::Revert.take(&state);
    let Some(j) = about?.filter(|j| !j.previous.is_empty()) else {
        report.actions.push(HelperAction::Nothing);
        return Ok(());
    };
    flip_current(layout, &j.previous)?;
    Journal::clear(&state.join("update.json"))?;
    runner.run("systemctl", &["restart", "111node.service"])?;
    report
        .actions
        .push(HelperAction::Reverted { to: j.previous });
    Ok(())
}

/// Probation finalization: the daemon's sustained-green signal confirms the
/// journal; prune to exactly 2 (never during an open probation).
fn handle_health_confirmed(layout: &DaemonLayout, report: &mut HelperReport) -> anyhow::Result<()> {
    let state = layout.state_dir();
    if !Signal::Confirmed.stands(&state) {
        return Ok(());
    }
    let Some(mut j) = on_probation(layout, Signal::Confirmed)? else {
        Signal::Confirmed.take(&state);
        report.actions.push(HelperAction::Nothing);
        return Ok(());
    };
    j.health_confirmed = true;
    j.pending = false;
    j.write(&state.join("update.json"))?;
    // Last: until the journal has it, the guard goes by it.
    Signal::Confirmed.take(&state);
    prune_releases(layout, 2, None)?;
    report
        .actions
        .push(HelperAction::Finalized { version: j.version });
    Ok(())
}

/// Full pass over every pending signal (path-unit trigger): each handler runs, whatever became of the
/// ones before it (module doc). The first error is returned, the others are told here.
pub fn run_with(
    layout: &DaemonLayout,
    runner: &dyn Runner,
    now: impl Into<Now>,
) -> anyhow::Result<HelperReport> {
    let mut report = HelperReport::default();
    let done = [
        handle_update_request(layout, runner, &now.into(), &mut report),
        handle_revert_request(layout, runner, &mut report),
        handle_health_confirmed(layout, &mut report),
    ];
    for action in &report.actions {
        eprintln!("111 update-helper: {action:?}");
    }
    let mut errors = done.into_iter().filter_map(Result::err);
    let first = errors.next();
    for e in errors {
        eprintln!("111 update-helper: {e:#}");
    }
    first.map_or(Ok(report), Err)
}

/// Production entry (`111 update-helper`, root via 111node-update.service).
pub fn run() -> anyhow::Result<()> {
    crate::util::fs::daemon_readable_umask(); // the release it extracts is run by the daemon's user
    let layout = DaemonLayout {
        root: crate::util::paths::root(),
        etc: PathBuf::from("/etc/111"),
    };
    run_with(&layout, &crate::util::run::SystemRunner, Now::read())?;
    Ok(())
}
