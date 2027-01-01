//! Step 5 — packages (spec §Install flow Linux, online guaranteed): INSTALL the
//! transport prerequisites per distro family AND download the resolved closure
//! into `cache/packages/` (root-owned, offline reinstall assets) + the rns pip
//! closure into `cache/packages/python/` with a throwaway venv's own pip
//! ([`pip_closure`]: the host needs no `python3 -m pip`). Every cached artifact
//! is hash-recorded in the receipt. The Meshtastic presence reader's closure (Layer 5 §14) is not
//! fetched here: its lock rides in the release payload, so the stage step
//! downloads it into `cache/packages/presence/` with the build venv's own pip
//! (`stage::presence_venv`).
//!
//! **Third-party notices and the component cache (Layer 6 §2.1 rule 3, §15;
//! D26 #1 #5).** Before any third-party download the installer prints one
//! notice line per program (name, licence, where to read it) and records it
//! in the receipt ([`announce`]): the rns closure gets its line before
//! [`pip_closure`] ([`rns_notice`]); every optional component declared in the
//! binary's embedded `assets/components/` gets its line, and then its payload
//! is pre-downloaded into `cache/packages/<id>/` ([`cache_components`]): pip
//! closures with a throwaway venv's own pip (the [`pip_closure`] shape),
//! binaries through the fetcher with size and SHA-256 checked. A failed
//! download is a degrade branch, never fatal. Nothing is installed or started
//! here: that waits for a human to enable the component. The release's one pip
//! closure is the LXMF helper's (Layer 6 §6): declaration `lxmf.toml`, lock
//! `lxmf.lock.txt` beside it (byte-identical to the helper's
//! `lxmf-sidecar-lock.txt`), written as `<tool venv>/lxmf-lock.txt` and
//! downloaded into `cache/packages/lxmf/`, where enable builds `venvs/lxmf`
//! from it offline. A per-target binary
//! (Layer 6 C5: `deltachat-rpc-server`, Madmail) caches this machine's
//! target only (`manifest::host_triple`); a declaration with nothing to
//! install here (`Payload::Unavailable`: no build for this machine, or not in
//! this release, e.g. SimpleX) is skipped quietly, notice included: nothing is
//! downloaded for it.
//!
//! **Where a binary comes from (Layer 8 §11.3).** The origins of a pin are, in
//! order, the home hub's origin and the pinned upstream URL
//! ([`PayloadFetcher::fetch_pin`]), each asked at most once. No daemon has to
//! run: the hub is the one `fabric/settings` names ([`home_hub_origin`]), and a
//! node with no home hub asks the upstream alone. What a hub sends counts only
//! by the size and SHA-256 this signed binary pins, so it can delay an install,
//! for a bounded time ([`hub_bound`]), and never change one. The notice names
//! the origins before the download; its record in the receipt names the one the
//! bytes came from, once they are in the cache, and which bytes those were
//! ([`InstallNotice::source`]); after a download that failed it names none.
//! [`fetch_components`] writes the receipt as it goes, so a run cut short loses
//! neither. Enabling a component stays offline: there is no runtime fetch.

use super::context::InstallContext;
use super::receipt::{InstallNotice, PayloadSource, Receipt};
use crate::daemon::components::manifest::{url_file_name, Component, Payload};
use crate::daemon::fabric::{settings, FABRIC_DIR};
use crate::daemon::updater::fetch::Origin;
use crate::util::fs::{fd_path, open_dir_nofollow, read_regular};
use crate::util::http::{Fetcher, HttpException};
use anyhow::Context;
use std::cell::Cell;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Debian,
    Fedora,
    Arch,
    Unknown,
}

impl Family {
    pub fn of(distro: &str) -> Self {
        match distro {
            "debian" => Family::Debian,
            "fedora" => Family::Fedora,
            "arch" => Family::Arch,
            _ => Family::Unknown,
        }
    }
}

/// The pinned package set (spec step 5). python3+venv makes Bundle B real on
/// fresh images; iw feeds AP-mode probing; ca-certificates for TLS. No pip
/// package: every pip that runs is a venv's own ([`pip_closure`]) — Debian's
/// `python3-pip` would also pull `build-essential` and `python3-dev` in
/// (Recommends), and Fedora/Arch ship pip apart from python as well.
pub fn packages_for(family: Family) -> &'static [&'static str] {
    match family {
        Family::Debian => &["python3", "python3-venv", "iw", "ca-certificates"],
        Family::Fedora => &["python3", "iw", "ca-certificates"],
        Family::Arch => &["python", "iw", "ca-certificates"],
        Family::Unknown => &[],
    }
}

fn must(ctx: &InstallContext, program: &str, args: &[&str]) -> anyhow::Result<()> {
    let out = ctx.runner.run(program, args)?;
    anyhow::ensure!(
        out.ok(),
        "package step failed: {program} {} exited {}: {}",
        args.join(" "),
        out.status,
        out.stderr.trim()
    );
    Ok(())
}

/// Install packages + cache the closure. Degrades (receipt branch) rather than
/// failing when the distro is unknown or the cache download fails AFTER a
/// successful install (the node still runs; offline reinstall is degraded).
pub fn run(ctx: &InstallContext, family: Family, receipt: &mut Receipt) -> anyhow::Result<()> {
    let pkgs = packages_for(family);
    if pkgs.is_empty() {
        receipt
            .degrade_branches
            .push("unknown distro family: no packages installed; transport stub only".into());
        return Ok(());
    }
    let cache = ctx.layout.root.join("cache/packages");
    std::fs::create_dir_all(&cache)?;
    let cache_s = cache.to_string_lossy().into_owned();

    match family {
        Family::Debian => {
            // best-effort update (spec: apt-get update first, failure tolerated)
            let _ = ctx.runner.run("apt-get", &["update"]);
            let mut args: Vec<&str> = vec!["install", "-y"];
            args.extend_from_slice(pkgs);
            must(ctx, "apt-get", &args)?;

            let cache_arg = format!("Dir::Cache::archives={cache_s}");
            let mut dl_args: Vec<&str> = vec![
                "install",
                "-y",
                "--download-only",
                "--reinstall",
                "-o",
                &cache_arg,
            ];
            dl_args.extend_from_slice(pkgs);
            let dl = ctx.runner.run("apt-get", &dl_args)?;
            if !dl.ok() {
                receipt
                    .degrade_branches
                    .push("apt closure download failed; offline package cache incomplete".into());
            }
        }
        Family::Fedora => {
            let mut args: Vec<&str> = vec!["install", "-y"];
            args.extend_from_slice(pkgs);
            must(ctx, "dnf5", &args)?;

            let mut dl_args: Vec<&str> = vec!["download", "--resolve", "--destdir", &cache_s];
            dl_args.extend_from_slice(pkgs);
            let dl = ctx.runner.run("dnf5", &dl_args)?;
            if !dl.ok() {
                receipt
                    .degrade_branches
                    .push("dnf5 closure download failed; offline package cache incomplete".into());
            }
            let _ = ctx.runner.run("createrepo_c", &[&cache_s]);
        }
        Family::Arch => {
            let mut args: Vec<&str> = vec!["-S", "--noconfirm", "--needed"];
            args.extend_from_slice(pkgs);
            must(ctx, "pacman", &args)?;

            let mut dl_args: Vec<&str> = vec!["-Sw", "--noconfirm", "--cachedir", &cache_s];
            dl_args.extend_from_slice(pkgs);
            let dl = ctx.runner.run("pacman", &dl_args)?;
            if !dl.ok() {
                receipt.degrade_branches.push(
                    "pacman closure download failed; offline package cache incomplete".into(),
                );
            }
        }
        Family::Unknown => unreachable!("unknown family returns early"),
    }
    Ok(())
}

/// The throwaway venv whose pip downloads the rns closure ([`pip_closure`]),
/// inside the root-owned `cache/packages/` (on the node's own filesystem: a
/// `noexec` `/tmp` cannot break it); removed again before step 9 hashes
/// `cache/`.
pub const RNS_PIP_VENV: &str = "cache/packages/.rns-pip";

/// Download the rns pip closure into `cache/packages/python/` using the
/// hash-locked lockfile (spec §Transport) with the pip of a throwaway venv
/// ([`RNS_PIP_VENV`]), never the host's `python3 -m pip`: a fresh
/// Debian/Ubuntu has `python3-venv` but no pip module ("No module named
/// pip"), and without this closure the daemon's offline rns venv build
/// (`daemon::transport::venv::build`, `--no-index`) fails — a node with no
/// transport. The pip that downloads is then the one every venv bootstraps
/// (`ensurepip`), the same that installs the closure offline later.
/// Degrades when python3 or its `venv` module is absent (no venv, no
/// transport); a download that runs and fails is an install error.
pub fn pip_closure(
    ctx: &InstallContext,
    lockfile: &Path,
    receipt: &mut Receipt,
) -> anyhow::Result<()> {
    let tool = ctx.layout.root.join(RNS_PIP_VENV);
    remove_tool_venv(&tool)?; // a run killed mid-download left it behind
    let tool_s = tool.to_string_lossy().into_owned();
    let venv = ctx.runner.run("python3", &["-m", "venv", &tool_s]);
    if !venv.as_ref().is_ok_and(|o| o.ok()) {
        let _ = remove_tool_venv(&tool);
        receipt.degrade_branches.push(
            "python3/venv absent after package step: rns closure not prefetched; transport stub"
                .into(),
        );
        return Ok(());
    }
    let dest = ctx.layout.root.join("cache/packages/python");
    let downloaded = (|| -> anyhow::Result<()> {
        std::fs::create_dir_all(&dest)?;
        let dest_s = dest.to_string_lossy().into_owned();
        let lock_s = lockfile.to_string_lossy().into_owned();
        let pip = format!("{tool_s}/bin/pip");
        let out = ctx.runner.run(
            &pip,
            &["download", "--require-hashes", "-r", &lock_s, "-d", &dest_s],
        )?;
        anyhow::ensure!(
            out.ok(),
            "pip closure download failed (rns lockfile {}): {}",
            lock_s,
            out.stderr.trim()
        );
        Ok(())
    })();
    if let Err(e) = remove_tool_venv(&tool) {
        eprintln!("111 install: {e:#}");
    }
    downloaded
}

/// Remove [`RNS_PIP_VENV`] (a link is removed itself, never followed).
fn remove_tool_venv(tool: &Path) -> anyhow::Result<()> {
    let removed = match std::fs::symlink_metadata(tool) {
        Ok(meta) if meta.file_type().is_dir() => std::fs::remove_dir_all(tool),
        Ok(_) => std::fs::remove_file(tool),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => Err(e),
    };
    removed.map_err(|e| anyhow::anyhow!("cannot remove {}: {e}", tool.display()))
}

/// Hash-record every cached artifact into the receipt (relpath → sha256).
pub fn record_cache_hashes(cache_root: &Path, receipt: &mut Receipt) -> anyhow::Result<()> {
    let mut stack: Vec<PathBuf> = vec![cache_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if !dir.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(cache_root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let sha = crate::util::hash::sha256_file(&path)?;
                receipt.cache_hashes.insert(rel, sha);
            }
        }
    }
    Ok(())
}

/// Where the installer gets a pinned binary payload (the HTTPS [`Fetcher`];
/// tests pass a fake).
pub trait PayloadFetcher {
    fn fetch(&self, url: &str) -> anyhow::Result<Vec<u8>>;

    /// One file of the home hub's origin, at most `size` bytes of it, within
    /// [`hub_bound`].
    fn fetch_hub(&self, url: &str, size: u64) -> anyhow::Result<Vec<u8>> {
        // a hub that is away costs HUB_CONNECT, not the bound of a whole body
        Fetcher::for_lan(HUB_CONNECT, hub_bound(size), size)?
            .allowing_http(HttpException::HomeHubOrigin)
            .get(url)
    }

    /// The bytes a pin names, size and SHA-256 proven, from the first of its
    /// origins that has them (Layer 8 §11.3): here the upstream URL alone, the
    /// home hub's before it in the list [`cache_components`] and
    /// [`fetch_components`] ask through.
    fn fetch_pin(&self, sha256: &str, size: u64, upstream_url: &str) -> anyhow::Result<Fetched> {
        let bytes = self.fetch(upstream_url)?;
        Ok(Fetched {
            bytes: pinned(bytes, sha256, size).with_context(|| upstream_url.to_string())?,
            source: upstream_url.to_string(),
            passed_over: None,
        })
    }
}

impl PayloadFetcher for Fetcher {
    fn fetch(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        self.get(url)
    }
}

/// The bytes of a pin and where they came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub bytes: Vec<u8>,
    /// The origin, as the notice and the receipt name it.
    pub source: String,
    /// Why the home hub, asked first, is not that origin.
    pub passed_over: Option<String>,
}

/// `bytes` if they are the ones a pin names.
fn pinned(bytes: Vec<u8>, sha256: &str, size: u64) -> anyhow::Result<Vec<u8>> {
    let len = bytes.len();
    anyhow::ensure!(len as u64 == size, "{len} bytes, the pin says {size}");
    anyhow::ensure!(
        crate::util::hash::sha256_bytes(&bytes) == sha256,
        "sha256 does not match its pin"
    );
    Ok(bytes)
}

/// The longest wait for the home hub to take a connection.
const HUB_CONNECT: Duration = Duration::from_secs(3);

/// What a request to the home hub may take whatever the payload's size.
const HUB_ANSWER: Duration = Duration::from_secs(10);

/// The slowest home hub worth waiting for, bytes per second.
const HUB_FLOOR_RATE: u64 = 512 * 1024;

/// The longest one request for `size` bytes may hold up the upstream URL: 61 s
/// for the 26.8 MB Delta Chat core.
pub fn hub_bound(size: u64) -> Duration {
    HUB_ANSWER + Duration::from_secs(size / HUB_FLOOR_RATE)
}

/// The home hub's `origin_base` (Layer 7 §9.1 S4), `http://<hub
/// host>:11180/origin/v1/`, as `fabric/settings` under the node root names it;
/// `None` with no home hub, or one without an address.
///
/// The installer is root and that file is node111's to write: it is read
/// bounded, through no link, and all that is taken from it is the IP address
/// the daemon itself would dial as its hub, if it takes the file at all
/// ([`settings::home_hub_in`]). An error repeats nothing of the text.
pub fn home_hub_origin(root: &Path) -> anyhow::Result<Option<String>> {
    let dir = match open_dir_nofollow(&root.join(FABRIC_DIR)) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        dir => dir.context("fabric/settings cannot be read")?,
    };
    let inside = fd_path(&dir);
    // without /proc nothing is found in there, which does not mean there is no such file
    let reached = inside.metadata();
    reached.context("fabric/settings cannot be read (is /proc mounted?)")?;
    let read = read_regular(&inside.join(settings::SETTINGS_FILE), settings::MAX_FILE);
    let bytes = match read {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        read => read.context("fabric/settings cannot be read")?.0,
    };
    let text = std::str::from_utf8(&bytes).ok();
    let hub = text.and_then(|t| settings::home_hub_in(t).ok());
    let hub = hub.context("fabric/settings is not a file the daemon would take")?;
    let address = hub.and_then(|h| h.address);
    let origin = address.and_then(|a| Origin::home_hub(&a.ip().to_string()));
    Ok(origin.map(|o| o.label()))
}

/// The origins of a pin, in order (Layer 8 §11.3): the home hub's, then the
/// pinned upstream URL. Each is asked once per pin, and a hub that gave no
/// answer in its time is not asked again in this run.
struct OriginList<'a> {
    hub: Option<String>,
    hub_away: Cell<bool>,
    upstream: &'a dyn PayloadFetcher,
}

impl OriginList<'_> {
    fn hub_source(base: &str) -> String {
        format!("your home hub ({base})")
    }

    /// What a download will ask, as its notice says before it starts.
    fn plan(&self, upstream_url: &str) -> String {
        match &self.hub {
            Some(base) => format!("{}, or else {upstream_url}", Self::hub_source(base)),
            None => upstream_url.to_string(),
        }
    }
}

impl PayloadFetcher for OriginList<'_> {
    fn fetch(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        self.upstream.fetch(url)
    }

    fn fetch_pin(&self, sha256: &str, size: u64, upstream_url: &str) -> anyhow::Result<Fetched> {
        let Some(base) = &self.hub else {
            return self.upstream.fetch_pin(sha256, size, upstream_url);
        };
        let missed = if self.hub_away.get() {
            "your home hub gave no answer before".to_string()
        } else {
            let got = self
                .upstream
                .fetch_hub(&format!("{base}blob/{sha256}"), size);
            match got.and_then(|b| pinned(b, sha256, size)) {
                Ok(bytes) => {
                    return Ok(Fetched {
                        bytes,
                        source: Self::hub_source(base),
                        passed_over: None,
                    })
                }
                Err(e) => {
                    self.hub_away.set(no_answer(&e));
                    format!("your home hub did not serve it: {e:#}")
                }
            }
        };
        match self.upstream.fetch_pin(sha256, size, upstream_url) {
            Ok(f) => Ok(Fetched {
                passed_over: Some(missed),
                ..f
            }),
            Err(e) => Err(e.context(missed)),
        }
    }
}

/// Whether `err` (from [`PayloadFetcher::fetch_hub`]) says the hub was not
/// there or not in time, rather than that it answered with something else than
/// the payload.
fn no_answer(err: &anyhow::Error) -> bool {
    use ureq::Error::{BodyExceedsLimit, StatusCode};
    let of_the_request = err.chain().find_map(|e| e.downcast_ref::<ureq::Error>());
    of_the_request.is_some_and(|e| !matches!(e, StatusCode(_) | BodyExceedsLimit(_)))
}

/// One third-party notice line: the program, its licence, where to read it,
/// and the exact text (whose SHA-256 the receipt records).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub program: String,
    pub license: String,
    pub url: String,
    pub text: String,
    /// The origins the payload is asked from, when this run downloads one: not
    /// part of the text a human acknowledges at enable, nor of its hash.
    pub origins: Option<String>,
    /// The SHA-256 a pinned binary must have: a record's source counts for
    /// these bytes alone.
    pub payload: Option<String>,
}

impl Notice {
    /// The notice a component's declaration carries.
    pub fn of(c: &Component) -> Self {
        let payload = match &c.payload {
            Payload::Binary { sha256, .. } => Some(sha256.clone()),
            _ => None,
        };
        Notice {
            program: c.title.clone(),
            license: c.license.spdx.clone(),
            url: c.license.read_at.clone(),
            text: c.license.notice.clone(),
            origins: None,
            payload,
        }
    }

    /// The one line the installer prints.
    pub fn line(&self) -> String {
        let from = self.origins.as_ref();
        let from = from.map_or(String::new(), |o| format!(" This download comes from {o}"));
        format!(
            "111 install: notice: {} ({}; read it at {}): {}{from}",
            self.program, self.license, self.url, self.text
        )
    }

    /// The receipt's record of it, before any download: no source yet.
    pub fn record(&self) -> InstallNotice {
        InstallNotice {
            program: self.program.clone(),
            license: self.license.clone(),
            url: self.url.clone(),
            hash: crate::util::hash::sha256_bytes(self.text.as_bytes()),
            source: None,
        }
    }

    /// Whether `r` records this notice, with no source or one of these bytes.
    fn recorded_by(&self, r: &InstallNotice) -> bool {
        let of_these = |s: &PayloadSource| self.payload.as_ref() == Some(&s.sha256);
        let same = InstallNotice {
            source: None,
            ..r.clone()
        };
        r.source.as_ref().is_none_or(of_these) && self.record() == same
    }
}

/// The rns closure's notice (the Layer 1 venv gets the same one line, D26 #5).
pub fn rns_notice() -> Notice {
    Notice {
        program: "Reticulum (rns)".into(),
        license: "LicenseRef-Reticulum".into(),
        url: "https://github.com/markqvist/Reticulum/blob/master/LICENSE".into(),
        text: "Reticulum (rns) is the work of the Reticulum project (reticulum.network) and is \
               licensed under the Reticulum License; read it at \
               https://github.com/markqvist/Reticulum/blob/master/LICENSE. It is downloaded \
               from PyPI, unmodified, and runs as its own program. You install it: 111 is not \
               affiliated with the Reticulum project and is not its distributor."
            .into(),
        origins: None,
        payload: None,
    }
}

/// Print `n`'s one line to `out` and record it in the receipt — before the
/// download it announces. A notice already recorded is not repeated, unless it
/// names the origins of a download: the line says them each time. The record
/// takes the place of any the program has: an older one may name the source of
/// other bytes, or this download may fail.
pub fn announce(n: &Notice, receipt: &mut Receipt, out: &mut dyn std::io::Write) {
    if n.origins.is_none() && receipt.notices.iter().any(|r| n.recorded_by(r)) {
        return;
    }
    let _ = writeln!(out, "{}", n.line());
    receipt.notices.retain(|r| r.program != n.program);
    receipt.notices.push(n.record());
}

/// Record that the download `n` announced is in the cache and came from
/// `origin`.
fn settle(n: &Notice, origin: String, receipt: &mut Receipt) {
    let sha256 = n.payload.clone();
    if let Some(r) = receipt.notices.iter_mut().find(|r| n.recorded_by(r)) {
        r.source = sha256.map(|sha256| PayloadSource { origin, sha256 });
    }
}

/// The throwaway venv whose pip downloads component closures
/// ([`cache_components`]), removed again before step 9 hashes `cache/`.
pub const COMPONENTS_PIP_VENV: &str = "cache/packages/.components-pip";

/// Install-time cache intake (module doc): every declared component's notice
/// first (printed and recorded, so the record exists before any download),
/// then its payload into `cache/packages/<id>/`. A component whose payload
/// the release does not carry (no lock yet) is skipped quietly; a failed
/// download, a missing python3 or a payload failing its pin is a degrade
/// branch. Never fails the install.
///
/// A declaration with `[install] prefetch = false` (the Delta Chat core and
/// Madmail: the Raspberry Pi floor, AGENTS.md) is not downloaded and gets no
/// licence notice here: one line names the components and
/// [`manifest::fetch_command`], which runs [`fetch_components`] later. One
/// already in the cache is kept as it is.
///
/// [`manifest::fetch_command`]: crate::daemon::components::manifest::fetch_command
pub fn cache_components(
    ctx: &InstallContext,
    components: &[Component],
    fetcher: &dyn PayloadFetcher,
    receipt: &mut Receipt,
    out: &mut dyn std::io::Write,
) {
    let (now, later): (Vec<&Component>, Vec<&Component>) = components
        .iter()
        .filter(|c| !matches!(c.payload, Payload::Unavailable { .. }))
        .partition(|c| c.prefetch);
    let deferred: Vec<&Component> = later
        .into_iter()
        .filter(|c| {
            c.has_payload()
                && crate::daemon::components::registry::verify_cache(&ctx.layout.root, c).is_err()
        })
        .collect();
    if !deferred.is_empty() {
        let _ = writeln!(out, "{}", deferred_line(&deferred));
    }
    let now: Vec<Component> = now.into_iter().cloned().collect();
    // step 9 writes the receipt: one on disk means that 111 is installed
    let _ = cache_now(ctx, &now, fetcher, receipt, out, &|_| Ok(()));
}

/// The one line [`cache_components`] prints for the payloads it leaves to
/// [`manifest::fetch_command`] (names, sizes, the command).
///
/// [`manifest::fetch_command`]: crate::daemon::components::manifest::fetch_command
pub fn deferred_line(deferred: &[&Component]) -> String {
    let bytes: u64 = deferred
        .iter()
        .map(|c| match &c.payload {
            Payload::Binary { size, .. } => *size,
            _ => c.weight.cached_bytes,
        })
        .sum();
    let names: Vec<&str> = deferred.iter().map(|c| c.title.as_str()).collect();
    let ids: Vec<&str> = deferred.iter().map(|c| c.id.as_str()).collect();
    format!(
        "111 install: not pre-downloaded (optional, {:.1} MB): {}; to use them, fetch them later with `{}`",
        bytes as f64 / 1_000_000.0,
        names.join(", "),
        crate::daemon::components::manifest::fetch_command(&ids)
    )
}

/// `111 install --components <ids>` (§2.1 rule 3, `[install] prefetch =
/// false`): the same intake as [`cache_components`] for exactly these
/// components, whatever their `prefetch`: notice first (printed and
/// recorded), then the payload, size and SHA-256 checked against the pin in
/// this signed binary's declaration. A failed download is a degrade branch
/// the caller reports. `save` puts the receipt on disk before the first
/// download and after each binary that came: a run may be cut short at the
/// next. An error is one of `save`'s, and nothing is downloaded after it.
pub fn fetch_components(
    ctx: &InstallContext,
    components: &[Component],
    fetcher: &dyn PayloadFetcher,
    receipt: &mut Receipt,
    out: &mut dyn std::io::Write,
    save: &dyn Fn(&Receipt) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    cache_now(ctx, components, fetcher, receipt, out, save)
}

fn cache_now(
    ctx: &InstallContext,
    components: &[Component],
    fetcher: &dyn PayloadFetcher,
    receipt: &mut Receipt,
    out: &mut dyn std::io::Write,
    save: &dyn Fn(&Receipt) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let binaries: Vec<Binary> = components
        .iter()
        .filter_map(|c| Binary::to_fetch(ctx, c))
        .collect();
    let origins = OriginList {
        // asked for only when there is something to download
        hub: if binaries.is_empty() {
            None
        } else {
            home_hub_origin(&ctx.layout.root).unwrap_or_else(|e| {
                let _ = writeln!(out, "111 install: your home hub is not asked: {e:#}");
                None
            })
        },
        hub_away: Cell::new(false),
        upstream: fetcher,
    };
    for c in components {
        if matches!(c.payload, Payload::Unavailable { .. }) {
            continue;
        }
        let binary = binaries.iter().find(|b| b.component.id == c.id);
        let notice = binary.map_or_else(|| Notice::of(c), |b| b.notice(&origins));
        announce(&notice, receipt, out);
    }
    save(receipt)?;
    let pip: Vec<(&Component, &[u8])> = components
        .iter()
        .filter_map(|c| match &c.payload {
            Payload::Pip {
                lock_bytes: Some(lock),
                ..
            } => Some((c, &lock[..])),
            _ => None,
        })
        .collect();
    if !pip.is_empty() {
        cache_pip_closures(ctx, &pip, receipt);
    }
    for b in &binaries {
        let id = &b.component.id;
        match b.fetch(&origins) {
            Ok(got) => {
                let notice = b.notice(&origins);
                if origins.hub.is_some() {
                    let why = got.passed_over.map_or(String::new(), |w| format!(" ({w})"));
                    let _ = writeln!(
                        out,
                        "111 install: {}: downloaded from {}{why}",
                        notice.program, got.source
                    );
                }
                settle(&notice, got.source, receipt);
                save(receipt)?;
            }
            Err(e) => receipt.degrade_branches.push(format!(
                "component {id}: payload not cached ({e:#}); enabling it needs the file in cache/packages/{id}/"
            )),
        }
    }
    Ok(())
}

fn cache_pip_closures(ctx: &InstallContext, pip: &[(&Component, &[u8])], receipt: &mut Receipt) {
    let tool = ctx.layout.root.join(COMPONENTS_PIP_VENV);
    if let Err(e) = remove_tool_venv(&tool) {
        eprintln!("111 install: {e:#}");
    }
    let tool_s = tool.to_string_lossy().into_owned();
    let venv = ctx.runner.run("python3", &["-m", "venv", &tool_s]);
    if !venv.as_ref().is_ok_and(|o| o.ok()) {
        let _ = remove_tool_venv(&tool);
        for (c, _) in pip {
            receipt.degrade_branches.push(format!(
                "component {}: python3/venv absent, closure not cached",
                c.id
            ));
        }
        return;
    }
    let pip_bin = format!("{tool_s}/bin/pip");
    for (c, lock) in pip {
        let result = (|| -> anyhow::Result<()> {
            // the lock beside the tool venv (created by `venv`; made here too)
            std::fs::create_dir_all(&tool)?;
            let lock_path = tool.join(format!("{}-lock.txt", c.id));
            crate::util::fs::atomic_write(&lock_path, lock, 0o644)?;
            let dest = ctx.layout.root.join("cache/packages").join(&c.id);
            std::fs::create_dir_all(&dest)?;
            let dest_s = dest.to_string_lossy().into_owned();
            let lock_s = lock_path.to_string_lossy().into_owned();
            let out = ctx.runner.run(
                &pip_bin,
                &["download", "--require-hashes", "-r", &lock_s, "-d", &dest_s],
            )?;
            anyhow::ensure!(out.ok(), "pip download failed: {}", out.stderr.trim());
            Ok(())
        })();
        if let Err(e) = result {
            receipt
                .degrade_branches
                .push(format!("component {}: closure not cached ({e:#})", c.id));
        }
    }
    if let Err(e) = remove_tool_venv(&tool) {
        eprintln!("111 install: {e:#}");
    }
}

/// A pinned file that `cache/packages/<id>/<name>` does not hold yet.
struct Binary<'a> {
    component: &'a Component,
    url: &'a str,
    sha256: &'a str,
    size: u64,
    dir: PathBuf,
}

impl<'a> Binary<'a> {
    /// `c`'s payload, if it is a binary and not cached: a matching file is kept
    /// without a download.
    fn to_fetch(ctx: &InstallContext, c: &'a Component) -> Option<Self> {
        let Payload::Binary { url, sha256, size } = &c.payload else {
            return None;
        };
        let dir = ctx.layout.root.join("cache/packages").join(&c.id);
        let cached = url_file_name(url).is_some_and(|name| {
            let file = dir.join(name);
            std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() == *size)
                && crate::util::hash::sha256_file(&file).ok().as_ref() == Some(sha256)
        });
        (!cached).then_some(Binary {
            component: c,
            url,
            sha256,
            size: *size,
            dir,
        })
    }

    /// The component's notice, naming the origins this download asks.
    fn notice(&self, origins: &OriginList) -> Notice {
        Notice {
            origins: Some(origins.plan(self.url)),
            ..Notice::of(self.component)
        }
    }

    /// Fetch it into its place: the size and the SHA-256 match before it lands
    /// (atomic write). What is returned holds no bytes any more.
    fn fetch(&self, origins: &OriginList) -> anyhow::Result<Fetched> {
        let name = url_file_name(self.url);
        let name = name.with_context(|| format!("no file name in {}", self.url))?;
        let mut got = origins.fetch_pin(self.sha256, self.size, self.url)?;
        std::fs::create_dir_all(&self.dir)?;
        let bytes = std::mem::take(&mut got.bytes);
        crate::util::fs::atomic_write(&self.dir.join(name), &bytes, 0o644)?;
        Ok(got)
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    /// A fake [`PayloadFetcher`]: serves fixed bytes per URL and logs every
    /// request (nothing reaches the network).
    struct FakeFetcher {
        files: Vec<(String, Vec<u8>)>,
        log: std::cell::RefCell<Vec<String>>,
    }

    impl PayloadFetcher for FakeFetcher {
        fn fetch(&self, url: &str) -> anyhow::Result<Vec<u8>> {
            self.log.borrow_mut().push(url.to_string());
            self.files
                .iter()
                .find(|(u, _)| u == url)
                .map(|(_, b)| b.clone())
                .ok_or_else(|| anyhow::anyhow!("404 {url}"))
        }
    }

    /// A per-target binary declaration: this machine's target pins `bin`,
    /// another target pins other bytes; `extra` appends tables.
    fn per_target(id: &str, bin: &[u8], host: bool, extra: &str) -> Component {
        let here = crate::daemon::components::manifest::host_triple();
        let other = if here == "riscv64-linux" {
            "s390x-linux"
        } else {
            "riscv64-linux"
        };
        let host_table = if host {
            format!(
                "[payload.targets.{here}]\nurl = \"https://example.invalid/dl/{id}-{here}\"\nsha256 = \"{}\"\nsize = {}\n",
                crate::util::hash::sha256_bytes(bin),
                bin.len()
            )
        } else {
            String::new()
        };
        let toml = format!(
            r#"id = "{id}"
adapter = "app:{id}"
title = "Title {id}"
[payload]
kind = "binary"
{host_table}[payload.targets.{other}]
url = "https://example.invalid/dl/{id}-{other}"
sha256 = "{}"
size = 3
[run]
program = "{{payload}}"
health = "none"
[license]
spdx = "MPL-2.0"
read_at = "https://example.invalid/LICENSE"
notice = "Notice of {id}. You install it."
{extra}"#,
            "b".repeat(64)
        );
        crate::daemon::components::manifest::parse(&format!("{id}.toml"), toml.as_bytes(), |_| None)
            .unwrap()
    }

    #[test]
    fn binary_payloads_are_pinned_per_target_and_prefetch_false_waits_for_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let runner =
            crate::testkit::MockRunner::new(Vec::<(String, crate::util::run::Output)>::new());
        let env = crate::testkit::MapEnv::new();
        let ctx = InstallContext {
            layout: crate::daemon::DaemonLayout {
                root: root.clone(),
                etc: root.join("etc"),
            },
            fs_root: root.clone(),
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
        let here = crate::daemon::components::manifest::host_triple();
        let good_bin = b"\x7fELF good payload".to_vec();
        let bad_bin = b"\x7fELF tampered bytes".to_vec();
        // `good`: this machine's pin, served intact → cached
        let good = per_target("good", &good_bin, true, "");
        // `evil`: served bytes of the pinned size that fail the sha256 → degrade
        let evil = per_target("evil", &good_bin, true, "");
        // `away`: no build for this machine → Payload::Unavailable, skipped quietly
        let away = per_target("away", b"x", false, "");
        assert!(matches!(away.payload, Payload::Unavailable { .. }));
        // `big`: prefetch = false → not downloaded, one line names the command
        let big = per_target("big", &good_bin, true, "[install]\nprefetch = false\n");
        assert!(!big.prefetch);
        let mut evil_served = bad_bin.clone();
        evil_served.resize(good_bin.len(), 0);
        let fetcher = FakeFetcher {
            files: vec![
                (
                    format!("https://example.invalid/dl/good-{here}"),
                    good_bin.clone(),
                ),
                (
                    format!("https://example.invalid/dl/evil-{here}"),
                    evil_served,
                ),
                (
                    format!("https://example.invalid/dl/big-{here}"),
                    good_bin.clone(),
                ),
            ],
            log: Default::default(),
        };
        let mut receipt = Receipt::new("2026.10.23");
        let mut out = Vec::new();
        let all = vec![good.clone(), evil.clone(), away.clone(), big.clone()];
        cache_components(&ctx, &all, &fetcher, &mut receipt, &mut out);
        let text = String::from_utf8(out).unwrap();

        // only this machine's URLs were requested, and never the deferred one
        let asked = fetcher.log.borrow().clone();
        assert_eq!(
            asked,
            vec![
                format!("https://example.invalid/dl/good-{here}"),
                format!("https://example.invalid/dl/evil-{here}"),
            ]
        );
        assert_eq!(
            std::fs::read(root.join(format!("cache/packages/good/good-{here}"))).unwrap(),
            good_bin
        );
        assert!(!root
            .join("cache/packages/evil")
            .join(format!("evil-{here}"))
            .exists());
        assert!(!root.join("cache/packages/away").exists());
        assert!(!root.join("cache/packages/big").exists());
        assert_eq!(
            receipt.degrade_branches.len(),
            1,
            "{:?}",
            receipt.degrade_branches
        );
        assert!(
            receipt.degrade_branches[0].contains("evil")
                && receipt.degrade_branches[0].contains("sha256")
        );
        // notices: good + evil only (away has nothing to download, big waits)
        let hashes: Vec<&str> = receipt.notices.iter().map(|n| n.hash.as_str()).collect();
        assert_eq!(hashes, vec![good.notice_hash(), evil.notice_hash()]);
        assert!(!text.contains("Title away"));
        let deferred: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("not pre-downloaded"))
            .collect();
        assert_eq!(deferred.len(), 1, "{text}");
        assert!(
            deferred[0].contains("Title big")
                && deferred[0].contains("`sudo 111 install --components big`"),
            "{text}"
        );

        // `111 install --components big` later: with no record on disk nothing is downloaded
        let before = fetcher.log.borrow().len();
        let mut fetch_big = |out: &mut Vec<u8>, save: &dyn Fn(&Receipt) -> anyhow::Result<()>| {
            let big = std::slice::from_ref(&big);
            fetch_components(&ctx, big, &fetcher, &mut receipt, out, save)
        };
        let full = fetch_big(&mut Vec::new(), &|_| anyhow::bail!("disk full"));
        assert_eq!(full.unwrap_err().to_string(), "disk full");
        assert_eq!(fetcher.log.borrow().len(), before);
        // notice, then the pinned download
        let mut out2 = Vec::new();
        fetch_big(&mut out2, &|_| Ok(())).unwrap();
        let text2 = String::from_utf8(out2).unwrap();
        assert!(text2.contains("111 install: notice: Title big"), "{text2}");
        assert_eq!(
            std::fs::read(root.join(format!("cache/packages/big/big-{here}"))).unwrap(),
            good_bin
        );
        assert!(receipt.notices.iter().any(|n| n.hash == big.notice_hash()));
        assert_eq!(receipt.degrade_branches.len(), 1);
        crate::daemon::components::registry::verify_cache(&root, &big).unwrap();

        // a re-run of the plain install: big is cached, so no line and no fetch
        let before = fetcher.log.borrow().len();
        let mut out3 = Vec::new();
        cache_components(
            &ctx,
            std::slice::from_ref(&big),
            &fetcher,
            &mut Receipt::new("2026.10.23"),
            &mut out3,
        );
        assert!(String::from_utf8(out3).unwrap().is_empty());
        assert_eq!(fetcher.log.borrow().len(), before);
    }

    #[test]
    fn a_notice_is_one_line_and_recorded_once() {
        let mut r = Receipt::new("2026.10.19");
        let mut out = Vec::new();
        let n = rns_notice();
        announce(&n, &mut r, &mut out);
        announce(&n, &mut r, &mut out);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains("Reticulum (rns)") && text.contains("LicenseRef-Reticulum"));
        assert!(text.contains("https://github.com/markqvist/Reticulum/blob/master/LICENSE"));
        assert_eq!(r.notices.len(), 1);
        assert_eq!(
            r.notices[0].hash,
            crate::util::hash::sha256_bytes(n.text.as_bytes())
        );
    }

    #[test]
    fn the_delta_chat_pins_are_the_spikes_per_target_binaries() {
        use crate::daemon::components::manifest::{embedded, parse_for};
        let files = embedded();
        let file = |name: &str| {
            files
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, b)| b.clone())
                .unwrap_or_else(|| panic!("{name} embedded"))
        };
        let pin = |name: &str, target: &str| {
            let c = parse_for(name, &file(name), |_| None, target).unwrap();
            match c.payload {
                Payload::Binary { url, sha256, size } => Some((url, sha256, size, c.run.program)),
                Payload::Unavailable { .. } => None,
                Payload::Pip { .. } => panic!("{name}: a binary"),
            }
        };
        let base = "https://github.com/chatmail/core/releases/download/v2.63.0/";
        assert_eq!(
            pin("deltachat.toml", "x86_64-linux"),
            Some((
                format!("{base}deltachat-rpc-server-x86_64-linux"),
                "57cab3291ecc55736f97964b3a2979e5e23a70abcc270f1ed515e995f540d517".into(),
                26_811_824,
                "deltachat-rpc-server-x86_64-linux".into()
            ))
        );
        assert_eq!(
            pin("deltachat.toml", "aarch64-linux").map(|p| (p.1, p.2)),
            Some((
                "040b0c3699361c9aa9776caf259d73b70c5892937f6f85836e26143ba1cdbd13".into(),
                21_009_952
            ))
        );
        assert_eq!(
            pin("deltachat.toml", "aarch64-android").map(|p| (p.1, p.2)),
            Some((
                "3e2d0c9306fccee78ccbd5b74c73430ed35dd1b31b31931abba97e8bbf9d658c".into(),
                21_897_944
            ))
        );
        let mm = "https://github.com/themadorg/madmail/releases/download/v2.30.5/";
        assert_eq!(
            pin("madmail.toml", "x86_64-linux"),
            Some((
                format!("{mm}madmail-linux-amd64"),
                "ad89fb23de9580cd736c7caa8136422415cb8779954c16e366d94f9325b989d1".into(),
                77_331_312,
                "madmail-linux-amd64".into()
            ))
        );
        assert_eq!(
            pin("madmail.toml", "aarch64-linux").map(|p| (p.1, p.2)),
            Some((
                "27e6e74d9a268f33bb23a12aa57e5bcb1e164f3d670e6fe3d2b2bb7e541f20b5".into(),
                73_479_752
            ))
        );
        // no armv7 asset from either project (spike §0), and no Madmail for Android
        assert_eq!(pin("madmail.toml", "arm-linux"), None);
        assert_eq!(pin("deltachat.toml", "arm-linux"), None);
        assert_eq!(pin("madmail.toml", "aarch64-android"), None);
        // SimpleX declares nothing to download
        assert_eq!(pin("simplex.toml", "x86_64-linux"), None);
    }

    #[test]
    fn a_component_notice_hash_is_the_enable_hash() {
        let all = crate::daemon::components::manifest::load_embedded();
        let c = all.iter().find(|c| c.id == "lxmf").unwrap();
        assert_eq!(Notice::of(c).record().hash, c.notice_hash());
        // the receipt keeps one record per program, so no two may share a name
        let mut names: Vec<String> = all.iter().map(|c| c.title.clone()).collect();
        names.push(rns_notice().program);
        names.sort();
        assert!(names.windows(2).all(|w| w[0] != w[1]), "{names:?}");
    }

    #[test]
    fn the_lxmf_closure_is_cached_under_its_id_with_its_notice_line() {
        let c = crate::daemon::components::manifest::load_embedded()
            .into_iter()
            .find(|c| c.id == "lxmf")
            .unwrap();
        // the intake names the tool-venv lock and the cache dir after the id
        assert!(matches!(
            &c.payload,
            Payload::Pip { lock, lock_bytes: Some(b), venv }
                if lock == "lxmf.lock.txt" && venv == "lxmf" && !b.is_empty()
        ));
        let line = Notice::of(&c).line();
        assert_eq!(line.lines().count(), 1);
        for must in [
            "Reticulum / LXMF helper",
            "LicenseRef-Reticulum",
            "https://github.com/markqvist/Reticulum/blob/master/LICENSE",
            "not their distributor",
        ] {
            assert!(line.contains(must), "{must}: {line}");
        }
    }
}
