//! Manifest fetch + verification + staging decision (one check).
//!
//! Contract order (spec §Updates): fetch manifest → verify minisig → check
//! floor → only then trust any pin. Clock faults surface as a class (minisign
//! verification is time-free — fetches degrade, verification doesn't).
//!
//! Layer 7 §9.2–§9.3 and §9.5 T3, T6:
//! - **Origins.** A check walks an [`Origin`] list in order; a fetch failure (a 404
//!   included) tries the next one. The visible order is `[home hub,
//!   install.111.network, GitHub Releases]` ([`UpdaterConfig::visible_order`]); the
//!   hourly loop checks the internet bases only, and none while
//!   [`UpdaterConfig::check_internet`] is off. The home hub's origin and
//!   `111 update --from` are checked by their own callers (Layer 7 L4).
//! - **The blob rule (S5).** An internet base fetches the payload at the signed
//!   `payload.url`; a hub, directory or typed-URL origin fetches
//!   `<origin>/blob/<sha256 of the pin>` and ignores `payload.url`. The pin's
//!   sha256 and size are checked either way (`stage::stage_payload`, and again by
//!   the root helper). Only an internet base writes `record_success`
//!   (`last-update-check.json`) and the clock-fault marker; the others write
//!   their per-origin record ([`ORIGINS_RECORD`]).
//! - **The staging lock (S1).** The whole fetch–stage–request sequence runs under
//!   `state/staging.lock` ([`stage::StagingLock`]).
//! - **T3.** A manifest whose `min-upgrade-from` is above the running release is
//!   refused before its payload is fetched.
//! - **T6.** `http://` reaches the fetcher only as the typed exception of a hub or
//!   typed-URL origin (`crate::util::http::HttpException`).
//!
//! Layer 8 §13.6 (5) (row L5): a release that migrates a store whose rollback copy
//! this node cannot keep ([`stage::CopyBound`]) is refused before its payload
//! is fetched, whatever origin offered it; what a human may accept instead stands
//! in memory ([`refused_space`]).

use super::stage::{self, CopyBound, LockTake, LockWait, NoCopy, RefusedSpace, StagingLock};
use crate::calver::Calver;
use crate::daemon::DaemonLayout;
use crate::floor::Floor;
use crate::manifest::{ChannelManifest, MANIFEST_MAX_BYTES, SIGNATURE_MAX_BYTES};
use crate::util::http::{Fetcher, HttpException};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Default channel endpoints (first-party only): own domain primary, GitHub
/// Releases page fallback (canonical artifact store per spec).
pub const DEFAULT_MANIFEST_BASE: &str = "https://install.111.network/stable";
pub const FALLBACK_MANIFEST_BASE: &str =
    "https://github.com/111-Network/os/releases/download/channel";

/// Target triple for payload selection (compile-time, matches the binary).
#[cfg(target_arch = "x86_64")]
pub const TARGET_TRIPLE: &str = "x86_64-unknown-linux-musl";
#[cfg(target_arch = "aarch64")]
pub const TARGET_TRIPLE: &str = "aarch64-unknown-linux-musl";

/// The three names every origin serves (Layer 7 §9.1).
pub const MANIFEST_NAME: &str = "channel-111-stable.toml";
pub const SIGNATURE_NAME: &str = "channel-111-stable.toml.minisig";

/// The payload cap of every fetch (the payload is read whole, §9.6).
pub const PAYLOAD_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// The per-origin record under `state/` (Layer 7 §9.2 S5, §9.3): each hub,
/// directory or typed-URL origin's last answer and the newest release it showed.
pub const ORIGINS_RECORD: &str = "update-origins.json";

/// Origins kept in [`ORIGINS_RECORD`]; the oldest-added one leaves first.
const ORIGINS_RECORD_MAX: usize = 16;
const ORIGINS_RECORD_MAX_BYTES: u64 = 64 * 1024;
/// The longest detail recorded, shown or logged ([`display_safe`]).
pub const DETAIL_MAX_CHARS: usize = 300;

/// The reason recorded, shown and logged when `parse_verified` refuses an origin's manifest
/// (§9.5 T2, T6; row L4): one fixed class, never the parser's text, which can quote the offered
/// bytes before anything in them verified. The same text as the origin store's refusal of the
/// same class (D7's `origin::UNVERIFIED_SIGNATURE`). It is the `detail` of every such refusal in
/// [`ORIGINS_RECORD`] and `GET /api/v1/update/origins`, and the whole [`FetchOutcome::Refused`]
/// reason of a hub, directory or typed-URL origin.
pub const UNVERIFIED: &str = crate::daemon::origin::UNVERIFIED_SIGNATURE;

/// Text from an error or a foreign source made safe to log, print or store (row L4): every
/// control character (a newline, a terminal escape, C1) and every invisible or bidirectional
/// formatting character is written as its `\u{..}` escape, and the result is capped at `max`
/// characters (`…` marks a cut). Printable text is kept as it is; nothing is ever a second line.
pub fn display_safe(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for c in s.chars() {
        let hidden = c.is_control()
            || matches!(
                c,
                '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{2069}'
                    | '\u{feff}'
            );
        let width = if hidden {
            c.escape_unicode().count()
        } else {
            1
        };
        if used + width > max {
            out.push('…');
            return out;
        }
        if hidden {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
        used += width;
    }
    out
}

/// An error's whole chain, [`display_safe`] and capped at [`DETAIL_MAX_CHARS`].
pub fn error_detail(e: &anyhow::Error) -> String {
    display_safe(&format!("{e:#}"), DETAIL_MAX_CHARS)
}

#[derive(Debug, Clone)]
pub struct UpdaterConfig {
    pub manifest_base: String,
    pub fallback_base: Option<String>,
    /// Running release calver.
    pub current_version: Calver,
    /// Fetch budget per call.
    pub timeout: Duration,
    /// `updates.check_internet` (Layer 7 §9.3, D30 Q2; default `true`, today's
    /// behaviour): `false` ⇒ no check contacts an internet base. Layer 7 L4 wires
    /// it to `state/relay.json`.
    pub check_internet: bool,
}

impl UpdaterConfig {
    pub fn production(current_version: Calver) -> Self {
        UpdaterConfig {
            manifest_base: DEFAULT_MANIFEST_BASE.to_string(),
            fallback_base: Some(FALLBACK_MANIFEST_BASE.to_string()),
            current_version,
            timeout: Duration::from_secs(30),
            check_internet: true,
        }
    }

    /// The internet bases in order (§9.3): what the hourly loop checks. Empty
    /// while `check_internet` is off.
    pub fn internet_origins(&self) -> Vec<Origin> {
        if !self.check_internet {
            return Vec::new();
        }
        std::iter::once(&self.manifest_base)
            .chain(self.fallback_base.iter())
            .map(|base| Origin::Internet { base: base.clone() })
            .collect()
    }

    /// The visible order `[home hub, install.111.network, GitHub Releases]`
    /// (§9.3): every origin this node knows, whether or not a check contacts it
    /// (`GET /api/v1/update/origins` lists them all; Layer 7 L4).
    pub fn visible_order(&self, home_hub: Option<Origin>) -> Vec<Origin> {
        home_hub
            .into_iter()
            .chain(
                std::iter::once(&self.manifest_base)
                    .chain(self.fallback_base.iter())
                    .map(|base| Origin::Internet { base: base.clone() }),
            )
            .collect()
    }
}

/// One update origin (Layer 7 §9.1–§9.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// The home hub's `origin_base` (§9.1, S4): `http://<hub host>:11180/origin/v1/`,
    /// fetched under [`HttpException::HomeHubOrigin`].
    HomeHub { base: String },
    /// An internet base ([`DEFAULT_MANIFEST_BASE`], [`FALLBACK_MANIFEST_BASE`]):
    /// the payload at the signed `payload.url`.
    Internet { base: String },
    /// `111 update --from <dir>` (§9.2): the three names read from the directory.
    Dir { path: PathBuf },
    /// `111 update --from <url>` (§9.2): a URL the user typed, fetched under
    /// [`HttpException::UserTypedFrom`] when it is `http://`.
    Url { base: String },
}

impl Origin {
    /// The home hub's origin from the host of its fabric address (§9.1, S4): the
    /// dashboard's `DEFAULT_PORT`, never `:80`. An IPv6 literal is bracketed. The
    /// host comes from a peer's record, so anything but an IP literal or a plain
    /// DNS name (letters, digits, `-`, `.`) is refused (`None`).
    pub fn home_hub(host: &str) -> Option<Origin> {
        let bracketed = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
        let bare = bracketed.unwrap_or(host);
        let host = if let Ok(v6) = bare.parse::<std::net::Ipv6Addr>() {
            format!("[{v6}]")
        } else if bracketed.is_none()
            && !bare.is_empty()
            && bare.len() <= 253
            && bare
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            bare.to_ascii_lowercase()
        } else {
            return None;
        };
        Some(Origin::HomeHub {
            base: format!(
                "http://{host}:{}/origin/v1/",
                crate::daemon::dashboard::DEFAULT_PORT
            ),
        })
    }

    /// An internet base: fetches `payload.url`, writes `record_success`.
    pub fn is_internet(&self) -> bool {
        matches!(self, Origin::Internet { .. })
    }

    /// `home_hub`, `internet`, `dir` or `url`.
    pub fn kind(&self) -> &'static str {
        match self {
            Origin::HomeHub { .. } => "home_hub",
            Origin::Internet { .. } => "internet",
            Origin::Dir { .. } => "dir",
            Origin::Url { .. } => "url",
        }
    }

    /// The base URL or the directory, as shown and recorded.
    pub fn label(&self) -> String {
        match self {
            Origin::HomeHub { base } | Origin::Internet { base } | Origin::Url { base } => {
                base.clone()
            }
            Origin::Dir { path } => path.to_string_lossy().into_owned(),
        }
    }

    fn http_exception(&self) -> Option<HttpException> {
        match self {
            Origin::HomeHub { .. } => Some(HttpException::HomeHubOrigin),
            Origin::Url { .. } => Some(HttpException::UserTypedFrom),
            Origin::Internet { .. } | Origin::Dir { .. } => None,
        }
    }
}

#[derive(Debug)]
pub enum FetchOutcome {
    UpToDate,
    Staged {
        version: Calver,
    },
    /// The run this one waited for on the staging lock already staged this
    /// release with this manifest; nothing was fetched or written again (§9.2).
    AlreadyStaged {
        version: Calver,
    },
    /// Manifest/sig/floor refusal — valid-looking but rejected (log-worthy).
    Refused {
        reason: String,
    },
    /// Fetch/clock problems — degraded, not refused.
    Degraded {
        reason: String,
        clock_fault: bool,
    },
    /// A non-blocking take found `state/staging.lock` held (§9.2): nothing was
    /// fetched or staged (`111 update --from` exits 75; Layer 7 L4).
    Held,
    /// The origin list was empty (`check_internet` off and no other origin):
    /// nothing was contacted.
    NoOrigin,
}

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".into())
}

/// Compare the HTTP Date of a fetched response against local time. A skew
/// beyond the threshold is a clock-fault class (Pi has no RTC).
fn clock_skewed(date_header: Option<&str>) -> bool {
    let Some(h) = date_header else { return false };
    let Ok(parsed) = time::OffsetDateTime::parse(h, &time::format_description::well_known::Rfc2822)
    else {
        return false;
    };
    let skew = (time::OffsetDateTime::now_utc() - parsed).abs();
    skew > time::Duration::hours(1)
}

/// Where an origin's bytes come from.
enum Source {
    Http { fetcher: Fetcher, base: String },
    Dir { path: PathBuf },
}

impl Source {
    fn open(origin: &Origin, timeout: Duration) -> anyhow::Result<Source> {
        Ok(match origin {
            Origin::HomeHub { base } | Origin::Internet { base } | Origin::Url { base } => {
                let mut fetcher = Fetcher::new(timeout, PAYLOAD_MAX_BYTES)?;
                if let Some(e) = origin.http_exception() {
                    fetcher = fetcher.allowing_http(e);
                }
                Source::Http {
                    fetcher,
                    base: base.trim_end_matches('/').to_string(),
                }
            }
            Origin::Dir { path } => Source::Dir { path: path.clone() },
        })
    }

    /// One of the origin's files (`name` is relative: the two manifest names or
    /// `blob/<sha256>`), at most `max` bytes, checked before the read.
    fn get(&self, name: &str, max: u64) -> anyhow::Result<Vec<u8>> {
        match self {
            Source::Http { fetcher, base } => fetcher.get_capped(&format!("{base}/{name}"), max),
            Source::Dir { path } => read_capped(&path.join(name), max),
        }
    }

    /// An absolute URL (an internet base's `payload.url`).
    fn get_url(&self, url: &str, max: u64) -> anyhow::Result<Vec<u8>> {
        match self {
            Source::Http { fetcher, .. } => fetcher.get_capped(url, max),
            Source::Dir { .. } => anyhow::bail!("a directory origin has no payload URL"),
        }
    }

    fn date(&self, name: &str) -> anyhow::Result<Option<String>> {
        match self {
            Source::Http { fetcher, base } => fetcher.head_date(&format!("{base}/{name}")),
            Source::Dir { .. } => Ok(None),
        }
    }
}

/// Read a regular file of at most `max` bytes; the size is checked before the
/// read and again while reading (the file may grow under us).
fn read_capped(path: &Path, max: u64) -> anyhow::Result<Vec<u8>> {
    let file = std::fs::File::open(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let meta = file.metadata()?;
    anyhow::ensure!(meta.is_file(), "{} is not a regular file", path.display());
    anyhow::ensure!(
        meta.len() <= max,
        "{} is {} bytes (at most {max})",
        path.display(),
        meta.len()
    );
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max + 1).read_to_end(&mut buf)?;
    anyhow::ensure!(
        buf.len() as u64 <= max,
        "{} grew past {max} bytes while read",
        path.display()
    );
    Ok(buf)
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The hourly check (§9.3): the internet bases in order, waiting for the staging
/// lock. With `check_internet` off it contacts nothing ([`FetchOutcome::NoOrigin`]).
pub fn check_once(cfg: &UpdaterConfig, layout: &DaemonLayout) -> anyhow::Result<FetchOutcome> {
    check_once_with(cfg, layout, None)
}

/// [`check_once`] with the hand-over a serving hub runs after a stage ([`AfterStage`]).
pub fn check_once_with(
    cfg: &UpdaterConfig,
    layout: &DaemonLayout,
    after: Option<AfterStage<'_>>,
) -> anyhow::Result<FetchOutcome> {
    check_origins_with(cfg, layout, &cfg.internet_origins(), LockWait::Wait, after)
}

/// A release this check staged, handed to [`AfterStage`] (Layer 7 §9.1, row L4): the bytes
/// that passed `parse_verified`, the payload whose sha256 and size matched its pin, and the
/// origin they came from. Handed over while `state/staging.lock` is still held, before
/// `state/update-request.json` is written (so the root helper has not yet moved the bundle).
pub struct Staged<'a> {
    /// The staged release.
    pub release: Calver,
    /// The verified manifest.
    pub manifest: &'a ChannelManifest,
    /// Its bytes, as verified.
    pub manifest_bytes: &'a [u8],
    /// Its minisign signature, as verified.
    pub signature: &'a str,
    /// `state/staging/<ver>/payload.tar.gz` (this node's own target, pin-checked).
    pub payload: &'a Path,
    /// Where it came from.
    pub origin: &'a Origin,
}

impl Staged<'_> {
    /// The blobs a directory origin holds for the payload pins of `targets` besides this
    /// node's own (§9.1 `origin.targets`): `<dir>/blob/<sha256>` files that exist. No other
    /// origin offers more than the own payload (nothing more is fetched, §9.2).
    pub fn other_blobs(&self, targets: &[String]) -> Vec<PathBuf> {
        let Origin::Dir { path } = self.origin else {
            return Vec::new();
        };
        targets
            .iter()
            .filter(|t| t.as_str() != TARGET_TRIPLE)
            .filter_map(|t| self.manifest.payload_for(t))
            .filter(|p| is_sha256_hex(&p.sha256))
            .map(|p| path.join("blob").join(&p.sha256))
            .filter(|b| std::fs::symlink_metadata(b).is_ok_and(|m| m.is_file()))
            .collect()
    }
}

/// What runs after a stage, under the staging lock (row L4: a serving hub admits the files into
/// `state/origin/`, D7's `Origin::admit`). It never fails the stage: it reports on its own.
pub type AfterStage<'a> = &'a (dyn Fn(&Staged<'_>) + Sync);

/// One check against `origins` in order, under `state/staging.lock` for the
/// whole fetch–stage–request sequence (§9.2, S1). `LockWait::NoWait` answers
/// [`FetchOutcome::Held`] when another run holds it. The first origin whose
/// manifest arrives decides; one that cannot be fetched (a 404 included), or
/// whose payload cannot be, passes to the next.
pub fn check_origins(
    cfg: &UpdaterConfig,
    layout: &DaemonLayout,
    origins: &[Origin],
    wait: LockWait,
) -> anyhow::Result<FetchOutcome> {
    check_origins_with(cfg, layout, origins, wait, None)
}

/// [`check_origins`] with the after-stage hand-over ([`AfterStage`]).
pub fn check_origins_with(
    cfg: &UpdaterConfig,
    layout: &DaemonLayout,
    origins: &[Origin],
    wait: LockWait,
    after: Option<AfterStage<'_>>,
) -> anyhow::Result<FetchOutcome> {
    check_origins_at(cfg, layout, origins, wait, after, stage::COPY_SECS_PER_GIB)
}

/// A round of the hourly loop: [`check_once_with`], and whether it was refused for want of a
/// rollback copy ([`CopyBound::refused`]). [`refused_space`] may hold another origin's refusal.
pub(super) fn check_round(
    cfg: &UpdaterConfig,
    layout: &DaemonLayout,
    after: Option<AfterStage<'_>>,
) -> (anyhow::Result<FetchOutcome>, bool) {
    let bound = CopyBound::new(stage::COPY_SECS_PER_GIB);
    let origins = cfg.internet_origins();
    let outcome = check_origins_under(cfg, layout, &origins, LockWait::Wait, after, &bound);
    (outcome, bound.refused())
}

/// [`check_origins_with`] with a store's rollback copy taken at `secs_per_gib` (Layer 8 §13.6 (5)):
/// every caller's is [`stage::COPY_SECS_PER_GIB`], a test sets its own.
pub fn check_origins_at(
    cfg: &UpdaterConfig,
    layout: &DaemonLayout,
    origins: &[Origin],
    wait: LockWait,
    after: Option<AfterStage<'_>>,
    secs_per_gib: u64,
) -> anyhow::Result<FetchOutcome> {
    let bound = CopyBound::new(secs_per_gib);
    check_origins_under(cfg, layout, origins, wait, after, &bound)
}

fn check_origins_under(
    cfg: &UpdaterConfig,
    layout: &DaemonLayout,
    origins: &[Origin],
    wait: LockWait,
    after: Option<AfterStage<'_>>,
    bound: &CopyBound,
) -> anyhow::Result<FetchOutcome> {
    if origins.is_empty() {
        return Ok(FetchOutcome::NoOrigin);
    }
    let lock = match StagingLock::acquire(&layout.state_dir(), wait)? {
        LockTake::Taken(lock) => lock,
        LockTake::Held => return Ok(FetchOutcome::Held),
    };
    let mut failures = Vec::new();
    for origin in origins {
        match check_origin(cfg, layout, origin, &lock, after, bound)? {
            Step::Done(outcome) => return Ok(outcome),
            Step::Next(why) => failures.push(format!("{}: {why}", origin.label())),
        }
    }
    Ok(FetchOutcome::Degraded {
        reason: format!("no origin answered ({})", failures.join("; ")),
        clock_fault: false,
    })
}

enum Step {
    Done(FetchOutcome),
    /// This origin could not be fetched from: try the next.
    Next(String),
}

fn check_origin(
    cfg: &UpdaterConfig,
    layout: &DaemonLayout,
    origin: &Origin,
    lock: &StagingLock,
    after: Option<AfterStage<'_>>,
    bound: &CopyBound,
) -> anyhow::Result<Step> {
    let state_dir = layout.state_dir();
    let source = Source::open(origin, cfg.timeout)?;

    // 1. Fetch the manifest and its signature.
    let fetched = source
        .get(MANIFEST_NAME, MANIFEST_MAX_BYTES as u64)
        .and_then(|toml| {
            let sig = source.get(SIGNATURE_NAME, SIGNATURE_MAX_BYTES as u64)?;
            let sig = String::from_utf8(sig).map_err(|_| anyhow::anyhow!("minisig not UTF-8"))?;
            Ok((toml, sig))
        });
    let (manifest_bytes, sig_text) = match fetched {
        Ok(v) => v,
        Err(e) => {
            let detail = error_detail(&e);
            note_origin(layout, origin, unreachable(&e), None, Some(detail.clone()))?;
            return Ok(Step::Next(format!("manifest fetch failed: {detail}")));
        }
    };
    // Clock-fault is a surfaced class regardless of outcome (spec §Updates): a
    // marker the dashboard reads, from an internet base's Date header only (a
    // hub's clock is no better than ours; no extra request to one).
    if origin.is_internet() {
        let date_header = source.date(MANIFEST_NAME).unwrap_or(None);
        let clock_fault = clock_skewed(date_header.as_deref());
        set_clock_fault_marker(layout, clock_fault, date_header.as_deref())?;
    }

    // 2. Verify (minisig + floor), then trust.
    let floor = Floor::read(&state_dir.join("floor.json"))?.unwrap_or_else(Floor::initial);
    let manifest = match ChannelManifest::parse_verified(
        &manifest_bytes,
        &sig_text,
        super::MANIFEST_PUBKEY.trim(),
        &floor,
    ) {
        Ok(m) => m,
        Err(e) => {
            // The parser's text can quote the offered bytes (a TOML error shows the offending
            // line): the record, and so the API, carry the fixed class only (row L4).
            note_origin(
                layout,
                origin,
                Answer::Refused,
                None,
                Some(UNVERIFIED.to_string()),
            )?;
            let reason = if origin.is_internet() {
                // a first-party https base: the hourly loop's journal line keeps the parser's
                // text, as before, escaped and capped
                error_detail(&e)
            } else {
                // plain http on the LAN (T6), a stick or a typed URL: only the fixed class leaves
                // this function; a debug build logs the detail, escaped and capped (as D7 does)
                if cfg!(debug_assertions) {
                    eprintln!(
                        "111 updater: {UNVERIFIED} ({} origin): {}",
                        origin.kind(),
                        error_detail(&e)
                    );
                }
                UNVERIFIED.to_string()
            };
            return Ok(Step::Done(FetchOutcome::Refused { reason }));
        }
    };
    let release = manifest.release();

    // 3. Newer than what runs?
    if release <= cfg.current_version {
        succeeded(layout, origin, Answer::UpToDate, release)?;
        return Ok(Step::Done(FetchOutcome::UpToDate));
    }

    // 4. T3 (§9.5): never stage a release that refuses an upgrade from ours.
    if manifest.min_upgrade_from() > cfg.current_version {
        let reason = format!(
            "release {release} needs at least {} installed (min-upgrade-from); this node runs {}",
            manifest.min_upgrade_from(),
            cfg.current_version
        );
        set_refused_space(&state_dir, origin, release, Vec::new());
        note_origin(layout, origin, Answer::Refused, Some(release), None)?;
        return Ok(Step::Done(FetchOutcome::Refused { reason }));
    }

    // 5. The payload for our triple.
    let Some(payload) = manifest.payload_for(TARGET_TRIPLE) else {
        set_refused_space(&state_dir, origin, release, Vec::new());
        note_origin(layout, origin, Answer::Refused, Some(release), None)?;
        return Ok(Step::Done(FetchOutcome::Refused {
            reason: format!("manifest ships no payload for {TARGET_TRIPLE}"),
        }));
    };
    let manifest_sha = crate::util::hash::sha256_bytes(&manifest_bytes);
    // The run this one waited for may have staged exactly this (§9.2: a
    // concurrent run stages once). The home hub's origin, asked again and
    // again as the link to it comes and goes (§9.3, `hub::WAITS`), never fetches or stages again a
    // release whose request already stands with its bundle in place (row L4): a
    // flapping link costs the manifest, never the payload, a staging rewrite or
    // a new run of the root helper (the request file is not touched).
    let once = lock.waited() || matches!(origin, Origin::HomeHub { .. });
    if once && stage::already_requested(&state_dir, &release, &manifest_sha) {
        succeeded(layout, origin, Answer::Staged, release)?;
        return Ok(Step::Done(FetchOutcome::AlreadyStaged { version: release }));
    }
    // Layer 8 §13.6 (5): never stage a release whose migration this node could not take back.
    let refused = bound.judge(&layout.root, release, manifest.stores()).err();
    let stores = refused.as_ref().map(|r| r.stores.clone());
    set_refused_space(&state_dir, origin, release, stores.unwrap_or_default());
    if let Some(NoCopy { reason, .. }) = refused {
        let detail = Some(reason.clone());
        note_origin(layout, origin, Answer::Refused, Some(release), detail)?;
        if origin.is_internet() {
            // the check itself went well: `last_check` is the age of the refusal shown
            record_success(layout)?;
        }
        return Ok(Step::Done(FetchOutcome::Refused { reason }));
    }
    // The blob rule (S5): an internet base at the signed URL; any other origin
    // at blob/<sha256 of the pin>, never at payload.url.
    let cap = payload.size.min(PAYLOAD_MAX_BYTES);
    let tarball = if origin.is_internet() {
        source.get_url(&payload.url, cap)
    } else if is_sha256_hex(&payload.sha256) {
        source.get(&format!("blob/{}", payload.sha256), cap)
    } else {
        note_origin(layout, origin, Answer::Refused, Some(release), None)?;
        return Ok(Step::Done(FetchOutcome::Refused {
            reason: "the payload pin's sha256 is not 64 lowercase hex digits".into(),
        }));
    };
    let tarball = match tarball {
        Ok(t) => t,
        Err(e) => {
            let detail = error_detail(&e);
            note_origin(
                layout,
                origin,
                unreachable(&e),
                Some(release),
                Some(detail.clone()),
            )?;
            return Ok(Step::Next(format!("payload fetch failed: {detail}")));
        }
    };
    let staged = stage::stage_payload(&tarball, payload, &state_dir.join("staging"), &release);
    let staged = match staged {
        Ok(staged) => staged,
        Err(e) => {
            // the reason stands beside the origin, so nobody waits for a hub whose payload is wrong;
            // a fault of this node's own disk is not the origin's answer
            if e.is::<stage::NotThePayload>() {
                let detail = Some(error_detail(&e));
                note_origin(layout, origin, Answer::Refused, Some(release), detail)?;
            }
            return Err(e);
        }
    };
    // Layer 5 cross-check (os/5-messaging/README.md §19 L1): the staged tree's
    // bin/meshmud, panel bundles and presence lock against the manifest's pins.
    // Advisory here — the root helper repeats it on the tree it extracts itself
    // (D12) — but a release whose payload disagrees with its own manifest is
    // refused now, its staging bundle removed and the helper never asked.
    if let Err(e) = manifest.verify_layer5_tree(&staged.join("tree"), TARGET_TRIPLE) {
        let _ = std::fs::remove_dir_all(&staged);
        note_origin(
            layout,
            origin,
            Answer::Refused,
            Some(release),
            Some(error_detail(&e)),
        )?;
        return Ok(Step::Done(FetchOutcome::Refused {
            reason: format!("payload disagrees with the manifest's Layer 5 pins: {e:#}"),
        }));
    }
    // The root helper re-verifies from the staging bundle alone (D12): the
    // signed channel manifest + its minisig ride alongside the tarball.
    crate::util::fs::atomic_write(&staged.join(MANIFEST_NAME), &manifest_bytes, 0o644)?;
    crate::util::fs::atomic_write(&staged.join(SIGNATURE_NAME), sig_text.as_bytes(), 0o644)?;
    if let Some(after) = after {
        after(&Staged {
            release,
            manifest: &manifest,
            manifest_bytes: &manifest_bytes,
            signature: &sig_text,
            payload: &staged.join("payload.tar.gz"),
            origin,
        });
    }
    stage::write_update_request(&state_dir, &release, &manifest_sha, &staged)?;
    succeeded(layout, origin, Answer::Staged, release)?;
    Ok(Step::Done(FetchOutcome::Staged { version: release }))
}

/// A refusal that stands ([`refused_space`]).
struct Standing {
    release: Calver,
    /// The origins that offered the release.
    from: Vec<Origin>,
    stores: Vec<RefusedSpace>,
}

/// The refusal that stands, by `state/` directory (the daemon has one).
static REFUSED_SPACE: Mutex<BTreeMap<PathBuf, Standing>> = Mutex::new(BTreeMap::new());

fn refusals() -> MutexGuard<'static, BTreeMap<PathBuf, Standing>> {
    REFUSED_SPACE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The update refused for want of a rollback copy (Layer 8 §13.6 (5), §16.2
/// `update_refused_space`): each store a human may let go without one. Held in memory from the check
/// that refused until a verified manifest says otherwise. No origin reached, or no manifest that
/// verifies, says nothing of the release and leaves it standing, and so does a hub or a directory
/// that is behind it; it goes with the last origin it came from ([`only_asked`]). A daemon that just
/// started has none until its first check.
pub fn refused_space(state_dir: &Path) -> Vec<RefusedSpace> {
    refusals()
        .get(state_dir)
        .map_or_else(Vec::new, |s| s.stores.clone())
}

/// Only the origins `asked` names are asked from now on. A refusal that came from none of them is
/// dropped: no check would take it back, and nobody offers what a human would accept.
pub(super) fn only_asked(state_dir: &Path, asked: impl Fn(&Origin) -> bool) {
    let mut all = refusals();
    if let Some(standing) = all.get_mut(state_dir) {
        standing.from.retain(asked);
        if standing.from.is_empty() {
            all.remove(state_dir);
        }
    }
}

/// What the check of `origin`, which offered `release`, says of the refusal.
fn set_refused_space(
    state_dir: &Path,
    origin: &Origin,
    release: Calver,
    stores: Vec<RefusedSpace>,
) {
    let mut all = refusals();
    let standing = all.get(state_dir);
    if stores.is_empty() {
        if origin.is_internet() || standing.is_none_or(|s| s.release <= release) {
            all.remove(state_dir);
        }
        return;
    }
    let mut from = standing
        .filter(|s| s.release == release)
        .map_or_else(Vec::new, |s| s.from.clone());
    if !from.contains(origin) {
        from.push(origin.clone());
    }
    let standing = Standing {
        release,
        from,
        stores,
    };
    all.insert(state_dir.to_path_buf(), standing);
}

/// A check that answered: `record_success` for an internet base, the per-origin
/// record for any other (S5).
fn succeeded(
    layout: &DaemonLayout,
    origin: &Origin,
    answer: Answer,
    release: Calver,
) -> anyhow::Result<()> {
    set_refused_space(&layout.state_dir(), origin, release, Vec::new());
    if origin.is_internet() {
        remember_internet(origin, answer, Some(release), None);
        record_success(layout)
    } else {
        note_origin(layout, origin, answer, Some(release), None)
    }
}

fn unreachable(e: &anyhow::Error) -> Answer {
    if crate::util::http::is_not_found(e)
        || e.chain().any(|c| {
            c.downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
        })
    {
        Answer::NotFound
    } else {
        Answer::Unreachable
    }
}

/// Persist last-successful-check (dashboard field + receipt of liveness). Only an
/// internet base's check writes it (Layer 7 §9.2, S5).
fn record_success(layout: &DaemonLayout) -> anyhow::Result<()> {
    let body = serde_json::json!({
        "schema": 1,
        "at": now_rfc3339(),
    });
    crate::util::fs::atomic_write(
        &layout.state_dir().join("last-update-check.json"),
        body.to_string().as_bytes(),
        0o644,
    )
}

/// An origin's last answer in [`ORIGINS_RECORD`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    UpToDate,
    Staged,
    Refused,
    /// A 404, or a missing file in a directory origin.
    NotFound,
    Unreachable,
}

/// One origin's entry in [`ORIGINS_RECORD`] (Layer 7 §9.3; T4's "newest release
/// seen: <calver> from <origin>"). `at` is shown, never ordered by; `newest_seen`
/// is the highest release of a manifest that verified. The answer's age comes from
/// `CLOCK_BOOTTIME` (`boot_id`, `boot_s`; row L4): the wall-clock `at` is read only
/// for a record of an earlier boot ([`OriginRecord::ago_s`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginRecord {
    pub kind: String,
    pub origin: String,
    pub answer: Answer,
    /// The release of the verified manifest this answer was about, if any.
    pub release: Option<String>,
    pub newest_seen: Option<String>,
    pub detail: Option<String>,
    pub at: String,
    /// The kernel's boot id when the answer came (absent in a record written before row L4).
    #[serde(default)]
    pub boot_id: Option<String>,
    /// `CLOCK_BOOTTIME` seconds when the answer came.
    #[serde(default)]
    pub boot_s: Option<u64>,
}

impl OriginRecord {
    /// Seconds since this answer (`GET /api/v1/update/origins` `last_answer.ago_s`, §9.3): the
    /// monotonic difference when the record is of this boot; otherwise the answer predates this
    /// boot, so it is at least the time since boot (the wall-clock difference from `at`, a
    /// display figure only, when that says more).
    pub fn ago_s(&self, now: &BootClock) -> u64 {
        match (&self.boot_id, self.boot_s, &now.boot_id) {
            (Some(rec), Some(at), Some(cur)) if rec == cur && at <= now.boot_s => now.boot_s - at,
            _ => {
                let wall = time::OffsetDateTime::parse(
                    &self.at,
                    &time::format_description::well_known::Rfc3339,
                )
                .ok()
                .map(|at| (time::OffsetDateTime::now_utc() - at).whole_seconds())
                .and_then(|s| u64::try_from(s).ok())
                .unwrap_or(0);
                wall.max(now.boot_s)
            }
        }
    }

    /// Whether the answer was a manifest that verified (up to date or staged).
    pub fn ok(&self) -> bool {
        self.answer.ok()
    }
}

impl Answer {
    /// Up to date or staged: a manifest that verified.
    pub fn ok(self) -> bool {
        matches!(self, Answer::UpToDate | Answer::Staged)
    }
}

/// The kernel's id of this boot.
pub const BOOT_ID_PATH: &str = "/proc/sys/kernel/random/boot_id";
const BOOT_ID_MAX: u64 = 64;

/// A point on the host's monotonic clock: the boot and its `CLOCK_BOOTTIME` second (never the
/// wall clock); the ages of [`ORIGINS_RECORD`] are read against it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootClock {
    /// The boot id (`None` when unreadable: every record then reads as of an earlier boot).
    pub boot_id: Option<String>,
    /// `CLOCK_BOOTTIME` seconds.
    pub boot_s: u64,
}

impl BootClock {
    /// The clock now (`boot_s` 0 when `clock_gettime` fails).
    pub fn now() -> BootClock {
        BootClock {
            boot_id: read_boot_id(Path::new(BOOT_ID_PATH)),
            boot_s: crate::util::clock::since_boot().map_or(0, |d| d.as_secs()),
        }
    }
}

/// The boot id in `path` (hex digits and dashes), size checked before the read.
pub(crate) fn read_boot_id(path: &Path) -> Option<String> {
    let bytes = read_capped(path, BOOT_ID_MAX).ok()?;
    let id = std::str::from_utf8(&bytes).ok()?.trim();
    (!id.is_empty() && id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'))
        .then(|| id.to_string())
}

/// An internet base's last answer this daemon lifetime (row L4, §9.3): in memory only (§9.2:
/// an internet check writes `record_success`, never [`ORIGINS_RECORD`]), aged on the monotonic
/// clock. One small entry per internet base.
#[derive(Debug, Clone)]
struct InternetAnswer {
    base: String,
    answer: Answer,
    newest_seen: Option<Calver>,
    detail: Option<String>,
    at: std::time::Instant,
}

static INTERNET_ANSWERS: std::sync::Mutex<Vec<InternetAnswer>> = std::sync::Mutex::new(Vec::new());

fn remember_internet(
    origin: &Origin,
    answer: Answer,
    release: Option<Calver>,
    detail: Option<String>,
) {
    let Origin::Internet { base } = origin else {
        return;
    };
    let mut all = INTERNET_ANSWERS.lock().unwrap_or_else(|p| p.into_inner());
    let previous = all
        .iter()
        .position(|a| a.base == *base)
        .map(|i| all.remove(i));
    let newest_seen = match (previous.and_then(|p| p.newest_seen), release) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    all.push(InternetAnswer {
        base: base.clone(),
        answer,
        newest_seen,
        detail: detail.map(|d| display_safe(&d, DETAIL_MAX_CHARS)),
        at: std::time::Instant::now(),
    });
    if all.len() > ORIGINS_RECORD_MAX {
        all.remove(0);
    }
}

/// One origin's last answer as `GET /api/v1/update/origins` shows it (`UpdateOrigin.last_answer`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastAnswer {
    /// A manifest that verified (up to date or staged).
    pub ok: bool,
    /// Seconds since, on the monotonic clock.
    pub ago_s: u64,
    /// What went wrong (untrusted text: an error naming the origin), if anything did.
    pub detail: Option<String>,
}

/// One row of `GET /api/v1/update/origins` (the contract's `UpdateOrigin`, §9.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OriginView {
    /// `hub`, `internet`, `directory` or `url`.
    pub kind: &'static str,
    /// The origin base (or the directory).
    pub url: String,
    /// `None` before this origin was asked.
    pub last_answer: Option<LastAnswer>,
    /// The newest release this origin served and this node verified (T4).
    pub newest_seen: Option<String>,
}

/// The rows of `GET /api/v1/update/origins` (§9.3, T4), in the order they are tried: the home
/// hub (`home_hub`: the caller gives it only while its announce carries `ROLE_ORIGIN`), the
/// internet bases of `cfg` (listed with `check_internet` off too: shown, never contacted), then
/// each directory or URL typed for `111 update --from`, oldest first. Ages are read against
/// `now`; nothing is written or fetched.
pub fn visible_origins(
    cfg: &UpdaterConfig,
    home_hub: Option<Origin>,
    state_dir: &Path,
    now: &BootClock,
) -> Vec<OriginView> {
    let records = origin_records(state_dir);
    let from_record = |r: &OriginRecord| LastAnswer {
        ok: r.ok(),
        ago_s: r.ago_s(now),
        detail: r.detail.clone(),
    };
    let internet = INTERNET_ANSWERS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let mut rows = Vec::new();
    for origin in cfg.visible_order(home_hub) {
        let label = origin.label();
        rows.push(match &origin {
            Origin::Internet { base } => {
                let a = internet.iter().find(|a| a.base == *base);
                OriginView {
                    kind: "internet",
                    url: label,
                    last_answer: a.map(|a| LastAnswer {
                        ok: a.answer.ok(),
                        ago_s: a.at.elapsed().as_secs(),
                        detail: a.detail.clone(),
                    }),
                    newest_seen: a.and_then(|a| a.newest_seen).map(|c| c.to_string()),
                }
            }
            _ => {
                let r = records
                    .iter()
                    .find(|r| r.kind == origin.kind() && r.origin == label);
                OriginView {
                    kind: "hub",
                    url: label,
                    last_answer: r.map(from_record),
                    newest_seen: r.and_then(|r| r.newest_seen.clone()),
                }
            }
        });
    }
    for r in &records {
        let kind = match r.kind.as_str() {
            "dir" => "directory",
            "url" => "url",
            _ => continue,
        };
        rows.push(OriginView {
            kind,
            url: r.origin.clone(),
            last_answer: Some(from_record(r)),
            newest_seen: r.newest_seen.clone(),
        });
    }
    rows
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct OriginsFile {
    schema: u32,
    origins: Vec<OriginRecord>,
}

/// The per-origin records (oldest-added first). A missing, oversized or
/// unparsable file reads as empty: it is the daemon's own display state.
pub fn origin_records(state_dir: &Path) -> Vec<OriginRecord> {
    read_capped(&state_dir.join(ORIGINS_RECORD), ORIGINS_RECORD_MAX_BYTES)
        .ok()
        .and_then(|b| serde_json::from_slice::<OriginsFile>(&b).ok())
        .filter(|f| f.schema == 1)
        .map(|f| f.origins)
        .unwrap_or_default()
}

/// Write a hub, directory or typed-URL origin's answer (S5); an internet base
/// writes `record_success` instead. Runs under the staging lock. `detail` is
/// stored [`display_safe`] (row L4: a refused manifest's is [`UNVERIFIED`]).
fn note_origin(
    layout: &DaemonLayout,
    origin: &Origin,
    answer: Answer,
    release: Option<Calver>,
    detail: Option<String>,
) -> anyhow::Result<()> {
    if origin.is_internet() {
        remember_internet(origin, answer, release, detail);
        return Ok(());
    }
    let state_dir = layout.state_dir();
    let clock = BootClock::now();
    let mut records = origin_records(&state_dir);
    let (kind, label) = (origin.kind(), origin.label());
    let previous = records
        .iter()
        .position(|r| r.kind == kind && r.origin == label)
        .map(|i| records.remove(i));
    let newest = previous
        .as_ref()
        .and_then(|r| r.newest_seen.as_deref())
        .and_then(|s| s.parse::<Calver>().ok());
    let newest_seen = match (newest, release) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    records.push(OriginRecord {
        kind: kind.to_string(),
        origin: label,
        answer,
        release: release.map(|r| r.to_string()),
        newest_seen: newest_seen.map(|r| r.to_string()),
        detail: detail.map(|d| display_safe(&d, DETAIL_MAX_CHARS)),
        at: now_rfc3339(),
        boot_id: clock.boot_id,
        boot_s: Some(clock.boot_s),
    });
    if records.len() > ORIGINS_RECORD_MAX {
        records.drain(..records.len() - ORIGINS_RECORD_MAX);
    }
    let body = serde_json::to_vec(&OriginsFile {
        schema: 1,
        origins: records,
    })?;
    crate::util::fs::atomic_write(&state_dir.join(ORIGINS_RECORD), &body, 0o644)
}

/// `state/clock-fault.json`: present ⇔ the last manifest response's Date
/// header skewed >1h from local time. Fetches degrade, verification (minisign,
/// time-free) doesn't (spec §Updates).
fn set_clock_fault_marker(
    layout: &DaemonLayout,
    skewed: bool,
    date_header: Option<&str>,
) -> anyhow::Result<()> {
    let path = layout.state_dir().join("clock-fault.json");
    if skewed {
        let body = serde_json::json!({
            "schema": 1,
            "kind": "clock-skew",
            "date_header": date_header.unwrap_or(""),
        });
        crate::util::fs::atomic_write(&path, body.to_string().as_bytes(), 0o644)
    } else {
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    // Fetch/stage coverage in tests/updater_stage.rs (fixture HTTP server); the
    // origin list's own rules here.
    use super::*;

    fn cfg() -> UpdaterConfig {
        UpdaterConfig::production("2026.10.01".parse().unwrap())
    }

    #[test]
    fn the_visible_order_and_the_internet_switch() {
        let mut c = cfg();
        let hub = Origin::home_hub("192.168.1.10").unwrap();
        assert_eq!(
            hub,
            Origin::HomeHub {
                base: "http://192.168.1.10:11180/origin/v1/".into()
            }
        );
        let order = c.visible_order(Some(hub.clone()));
        assert_eq!(
            order,
            vec![
                hub.clone(),
                Origin::Internet {
                    base: DEFAULT_MANIFEST_BASE.into()
                },
                Origin::Internet {
                    base: FALLBACK_MANIFEST_BASE.into()
                },
            ]
        );
        assert_eq!(c.internet_origins(), order[1..].to_vec());
        c.check_internet = false;
        assert!(c.internet_origins().is_empty());
        assert_eq!(
            c.visible_order(None).len(),
            2,
            "still listed, never contacted"
        );
    }

    #[test]
    fn origin_kinds_and_exceptions() {
        assert_eq!(
            Origin::home_hub("fd00::7"),
            Some(Origin::HomeHub {
                base: "http://[fd00::7]:11180/origin/v1/".into()
            })
        );
        assert_eq!(Origin::home_hub("[fd00::7]"), Origin::home_hub("fd00::7"));
        assert_eq!(
            Origin::home_hub("Hub.local"),
            Some(Origin::HomeHub {
                base: "http://hub.local:11180/origin/v1/".into()
            })
        );
        for bad in [
            "",
            "evil.example/x?",
            "u@10.0.0.1",
            "10.0.0.1:80",
            "[zz]",
            "a b",
        ] {
            assert_eq!(Origin::home_hub(bad), None, "{bad:?}");
        }
        let dir = Origin::Dir {
            path: "/media/stick".into(),
        };
        let url = Origin::Url {
            base: "http://10.0.0.2/r".into(),
        };
        let net = Origin::Internet {
            base: DEFAULT_MANIFEST_BASE.into(),
        };
        assert_eq!(
            Origin::home_hub("h").unwrap().http_exception(),
            Some(HttpException::HomeHubOrigin)
        );
        assert_eq!(url.http_exception(), Some(HttpException::UserTypedFrom));
        assert_eq!(net.http_exception(), None);
        assert_eq!(dir.http_exception(), None);
        assert!(net.is_internet() && !dir.is_internet() && !url.is_internet());
        assert_eq!(dir.label(), "/media/stick");
        assert_eq!(
            [dir.kind(), url.kind(), net.kind()],
            ["dir", "url", "internet"]
        );
    }

    #[test]
    fn an_empty_list_contacts_nothing_and_takes_no_lock() {
        let root = tempfile::tempdir().unwrap();
        let layout = DaemonLayout {
            root: root.path().to_path_buf(),
            etc: root.path().join("etc"),
        };
        let mut c = cfg();
        c.check_internet = false;
        assert!(matches!(
            check_once(&c, &layout).unwrap(),
            FetchOutcome::NoOrigin
        ));
        assert!(!StagingLock::path(&layout.state_dir()).exists());
    }

    /// Review of row L4: nothing foreign is ever a second log line, a terminal escape or a
    /// reordering of the text around it; printable text is kept; the cap holds.
    #[test]
    fn display_safe_escapes_what_could_forge_a_line() {
        let s = display_safe("a\nb\r\u{1b}[2J\u{202e}\u{85}\u{2028}é ok", 200);
        assert_eq!(
            s, "a\\u{a}b\\u{d}\\u{1b}[2J\\u{202e}\\u{85}\\u{2028}é ok",
            "{s}"
        );
        assert!(!s.chars().any(|c| c.is_control()));
        assert_eq!(display_safe("abcdef", 4), "abcd…");
        assert_eq!(
            display_safe("ab\ncd", 6),
            "ab…",
            "an escape is never cut in half"
        );
        assert_eq!(
            display_safe("this node's \"floor\"", 100),
            "this node's \"floor\""
        );
        let e = anyhow::anyhow!("outer\nline").context("ctx");
        assert_eq!(error_detail(&e), "ctx: outer\\u{a}line");
        assert!(
            display_safe(&"x".repeat(1000), DETAIL_MAX_CHARS)
                .chars()
                .count()
                <= DETAIL_MAX_CHARS + 1
        );
    }

    #[test]
    fn sha256_hex_is_strict() {
        assert!(is_sha256_hex(&"a".repeat(64)));
        assert!(!is_sha256_hex(&"A".repeat(64)));
        assert!(!is_sha256_hex(&"a".repeat(63)));
        assert!(!is_sha256_hex(&format!("../{}", "a".repeat(61))));
    }

    #[test]
    fn origin_records_keep_the_newest_seen_and_a_bound() {
        let root = tempfile::tempdir().unwrap();
        let layout = DaemonLayout {
            root: root.path().to_path_buf(),
            etc: root.path().join("etc"),
        };
        std::fs::create_dir_all(layout.state_dir()).unwrap();
        let hub = Origin::home_hub("10.0.0.1").unwrap();
        let r = |s: &str| Some(s.parse::<Calver>().unwrap());
        note_origin(&layout, &hub, Answer::Staged, r("2026.10.12"), None).unwrap();
        note_origin(&layout, &hub, Answer::UpToDate, r("2026.10.05"), None).unwrap();
        let recs = origin_records(&layout.state_dir());
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].answer, Answer::UpToDate);
        assert_eq!(recs[0].release.as_deref(), Some("2026.10.05"));
        assert_eq!(recs[0].newest_seen.as_deref(), Some("2026.10.12"));
        // an internet base never writes one
        let net = Origin::Internet {
            base: DEFAULT_MANIFEST_BASE.into(),
        };
        note_origin(&layout, &net, Answer::UpToDate, r("2026.10.20"), None).unwrap();
        assert_eq!(origin_records(&layout.state_dir()).len(), 1);
        for i in 0..20 {
            let o = Origin::Url {
                base: format!("http://10.0.0.{i}/"),
            };
            note_origin(&layout, &o, Answer::Unreachable, None, None).unwrap();
        }
        let recs = origin_records(&layout.state_dir());
        assert_eq!(recs.len(), ORIGINS_RECORD_MAX);
        assert_eq!(recs.last().unwrap().origin, "http://10.0.0.19/");
        assert!(
            !recs.iter().any(|r| r.kind == "home_hub"),
            "oldest left first"
        );
    }
}
