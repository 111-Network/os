//! `channel-111-stable.toml` — rustup-v2-style signed channel manifest.
//!
//! Order of operations is contractual (`os/7-relay/README.md` §9.5 T1, T2; S24):
//! **parse the untrusted bytes → walk the keychain from the compiled key → verify
//! the minisig under the generation reached → check the channel and the floor →
//! only then may any pin inside be trusted.** Use `parse_verified` for the full
//! chain (the one function the daemon's updater, the root helper and the installer
//! call); `parse` alone is for tooling/tests that handle signature verification
//! separately.
//!
//! ## Trust (§9.5 T1, T2)
//!
//! - **Channel (T1).** The verified manifest's `channel` must be [`STABLE_CHANNEL`],
//!   the only channel a node asks for (`channel-111-stable.toml`): a validly signed
//!   `beta` served under the stable name is refused.
//! - **Keychain walk (T2).** The compiled key anchors the generation whose
//!   `pubkey` decodes to the same key (the first such entry). Generation `g + 1`
//!   is reached only if its `pubkey` decodes and its `signature_by_previous` is a
//!   minisig over the exact bytes of that `pubkey` string (the base64 `RW…` line,
//!   no newline) that verifies under generation `g`'s key; the first broken link
//!   ends the chain, and nothing after it counts. The manifest must verify under
//!   the **highest** generation reached (a rotated-out key no longer signs), and
//!   that generation must be ≥ the floor's `highest_keychain_generation`. A
//!   keychain that does not list the compiled key (or an empty one) reaches no
//!   listed generation: the compiled key alone signs, counted as generation 0, so
//!   the floor check is at its strictest. On the `Ok` result the keychain holds
//!   only the entries up to the generation reached, none in that last case
//!   ([`ChannelManifest::keychain`], [`ChannelManifest::trusted_generation`]), so
//!   every caller that ratchets the floor from the keychain's maximum ratchets it
//!   to a generation it walked.
//!
//! ## TOML layout (canonical example: tests/fixtures/manifest/channel-111-stable.toml)
//!
//! ```toml
//! manifest-version = 1
//! date = "2026.10.12"            # manifest issue calver
//! channel = "stable"
//! release = "2026.10.12"         # calver of the release this manifest ships
//! min-upgrade-from = "2026.10.01"
//!
//! [pkg.111.target.x86_64-unknown-linux-musl]   # the `111` binary per target
//! url = "https://..."
//! sha256 = "<64 lowercase hex>"
//! size = 1234567
//!
//! [payload.x86_64-unknown-linux-musl]          # release payload tarball per target
//! url = "https://..."
//! sha256 = "..."
//! size = 123
//!
//! [apk.termux]        # termux-app
//! url = "..."
//! sha256 = "..."
//! size = 123
//! [apk.termux-boot]   # Termux:Boot
//! ...
//! [apk.termux-api]    # Termux:API
//! ...
//!
//! [[deb]]             # Termux .deb closure (ordered)
//! name = "openssh"
//! url = "..."
//! sha256 = "..."
//! size = 123
//!
//! [rns-lock]          # hash-locked pip requirements (the rns closure)
//! url = "..."
//! sha256 = "..."
//! size = 123
//!
//! [kb]                # KB snapshot (also inside the payload; pinned here for prefetch)
//! url = "..."
//! sha256 = "..."
//! size = 123
//!
//! [[keychain]]        # rotation chain: new keys signed by old, monotonic generations
//! generation = 0      # root generation (cold custody) has no signature_by_previous
//! pubkey = "RW..."
//! [[keychain]]
//! generation = 1
//! pubkey = "RW..."
//! signature_by_previous = "<detached minisig of the new pubkey, made by generation-0>"
//! ```
//!
//! Validation at parse time: sha256 fields must be 64-char lowercase hex, sizes > 0,
//! URLs must be http(s) (https in production; http is tolerated for loopback test
//! fixtures), keychain generations strictly consecutive starting at 0 and at most
//! [`KEYCHAIN_MAX`] of them, unknown fields rejected (`deny_unknown_fields` —
//! evolution bumps `manifest-version`). `parse_verified` refuses a manifest over
//! [`MANIFEST_MAX_BYTES`] or a signature over [`SIGNATURE_MAX_BYTES`] before it
//! parses either, and one over [`MANIFEST_MAX_MARKS`], nested deeper than it
//! ever is or with a dotted key (`a.b = 1`) before the TOML parser sees it; the
//! generator refuses to write one of those.
//!
//! ## Layer 5 entries (D20; `os/5-messaging/README.md` §2, §13, §14, §19 L1)
//!
//! Optional and additive. Each one rides **inside** the release payload as well, so
//! the updater, the root helper and the installer receive it only through the
//! pinned payload tarball and its `share/payload.manifest` tree check, exactly like
//! `bin/111` and `share/kb/` — nothing is fetched separately and nothing downloads
//! at runtime. The pins here name the CI-built bytes in the signed manifest, and
//! [`ChannelManifest::verify_layer5_tree`] cross-checks an extracted payload tree
//! against them (paths in [`layer5`]). The three Layer 1 actors call it right
//! after their own `verify_tree`: the root helper on the tree it extracts itself
//! (`update_helper.rs`, the authoritative check, D12), the installer on its fresh
//! extraction and in its "already staged" content probe (`install/stage.rs`), and
//! the updater on its staging tree (`daemon/updater/fetch.rs`, an early refusal
//! that removes the staging bundle). The release generator
//! (`manifest/gen-manifest.py`) runs the same check against each
//! `payload-<triple>.tar.gz` before it writes the pins.
//!
//! ```toml
//! [pkg.meshmud.target.x86_64-unknown-linux-musl]  # meshmud, built in CI from the pinned
//! url = "https://..."                             # upstream tarball (scripts/meshmud-build.sh;
//! sha256 = "..."                                  # static, conveyed per its .verdict); in that
//! size = 123                                      # target's payload as `bin/meshmud`
//!
//! [bundle.meshtastic-web]   # the Meshtastic web client (scripts/meshtastic-web-build.sh)
//! url = "https://..."       # its deterministic tar (meshtastic-web-<tag>.tar)
//! sha256 = "..."
//! size = 123
//! tree-sha256 = "..."       # the bundle hash: sha256 of the `sha256␠␠path` listing
//!                           # (WEB_TREE_SHA256); unpacked in every payload at
//!                           # `panels/meshtastic-web/`
//!
//! [presence-lock]           # the meshtastic-presence venv's hash-locked pip closure
//! url = "https://..."       # (meshtastic-presence-lock.txt); in every payload under
//! sha256 = "..."            # `share/meshtastic-presence/`; the node builds `venvs/presence`
//! size = 123                # from it with `pip install --require-hashes`, like `rns-lock`
//! ```
//!
//! Package and bundle names are open, as `[pkg.*.target.*]` always was
//! (`os/1-bootstrap/README.md`): a name this binary does not know parses — its pin
//! is validated like any other — and is otherwise ignored, so a later release can
//! add a package (D19 c's KISS-modem images) or a panel without stranding nodes
//! that run this binary. The closure lives in [`ChannelManifest::verify_layer5_tree`]
//! instead: every pinned bundle, known or not, must sit at `panels/<name>/` with
//! its tree hash, and nothing unpinned may sit under `panels/` (Wave 2 review B1
//! m6; lead decision, reversible by the owner). A bundle name must be one plain
//! path component, since it names a directory. A `meshmud` target needs a `111`
//! binary and a payload for the same triple (it rides in that payload).
//! `manifest-version` stays 1: no signed release has shipped yet, and the first
//! one carries these sections; how a reader learns of a newer layout (a
//! reader-version field or side-by-side manifests) is an open owner question to
//! settle before the first signed release.
//!
//! ## Layer 8 entry (D38; `os/8-storage/README.md` §13.6 (5), §21 L1)
//!
//! ```toml
//! [stores]                  # the schema version of each store this release writes
//! fabric = 5                # `fabric/store.db`
//! node_state = 1            # `node/state.db`
//! ```
//!
//! Optional and additive, `manifest-version` stays 1. The updater of the release before compares
//! them with the versions it writes ([`ChannelManifest::stores`], `daemon/updater/stage.rs`
//! `CopyBound`). Without the table, or for a store it does not name, no store is taken to
//! migrate, as before; a name this binary does not know is ignored, so a later release can add a
//! store. A version of a known store that is no version is refused with the whole manifest, never
//! read as none: a release would then go in without its check.

use crate::calver::Calver;
use crate::floor::Floor;
use crate::util::toml_text::{self, Limits};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// The only channel a node asks for (§9.5 T1): `parse_verified` refuses any other.
pub const STABLE_CHANNEL: &str = "stable";

/// Largest manifest `parse_verified` reads (checked before the TOML parse). A full
/// release manifest is a few KB; the cap only bounds what foreign bytes can cost.
pub const MANIFEST_MAX_BYTES: usize = 1024 * 1024;

/// Most marks (brackets, commas, dots, equals signs) a manifest holds. The keychain that names
/// the signing key is in the file, so its bytes are parsed before any signature is checked, and
/// each mark costs the parser about 1 KB. A release holds 90, a full keychain 1,280 more. A node
/// never updates to a release whose manifest it refuses, so `gen-manifest.py` holds every later one
/// to this release's bounds: raising this one gives a release no more room.
pub const MANIFEST_MAX_MARKS: usize = 8 * 1024;

/// Largest detached `.minisig` text `parse_verified` reads (a real one is ~300 B).
pub const SIGNATURE_MAX_BYTES: usize = 8 * 1024;

/// Most keychain generations a manifest may carry (bounds the T2 walk: one
/// signature check per link).
pub const KEYCHAIN_MAX: usize = 256;

/// The `meshmud` package (Layer 5 §14): the Meshtastic multiplexer, per target.
pub const MESHMUD_PACKAGE: &str = "meshmud";

/// Longest bundle name (it names the directory `panels/<name>/`).
const BUNDLE_NAME_MAX: usize = 64;

/// Where the Layer 5 assets sit inside a payload tree (= `releases/<ver>/`, i.e.
/// `current/`), and where the node builds the presence venv (Layer 5 §2, §13, §14;
/// `os/1-bootstrap/README.md` "Layer 5 amendments").
pub mod layer5 {
    /// meshmud's binary (`current/bin/meshmud`, Layer 5 §14).
    pub const MESHMUD_BIN: &str = "bin/meshmud";
    /// Parent of every static panel bundle (`current/panels/<name>/`, §13).
    pub const PANELS_DIR: &str = "panels";
    /// The presence reader's directory (script, lock, license; §14).
    pub const PRESENCE_DIR: &str = "share/meshtastic-presence";
    /// The presence venv lock inside the payload (pinned as `[presence-lock]`).
    pub const PRESENCE_LOCK: &str = "share/meshtastic-presence/meshtastic-presence-lock.txt";
    /// The presence venv, under the state root (`/var/lib/111/venvs/presence`),
    /// built on the node from [`PRESENCE_LOCK`] — never shipped prebuilt.
    pub const PRESENCE_VENV: &str = "venvs/presence";
}

/// Upper bounds for walking a bundle tree (a packaging error, not a bundle,
/// beyond these).
const BUNDLE_MAX_FILES: usize = 65_536;
const BUNDLE_MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedArtifact {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub target: String,
    pub artifact: PinnedArtifact,
}

/// Keychain rotation entry: new keys signed by old, monotonic generations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEntry {
    pub generation: u32,
    pub pubkey: String,
    /// Detached minisig of this pubkey made by the previous-generation key.
    /// None only on generation 0 (the cold-custody root).
    pub signature_by_previous: Option<String>,
}

/// A static panel bundle (Layer 5 §13): the deterministic tar CI built, and the
/// tree hash of its unpacked files as they sit at `panels/<name>/` in every payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    /// `artifact.name` is the bundle name (`meshtastic-web`).
    pub artifact: PinnedArtifact,
    /// sha256 of the `sha256␠␠relpath\n` listing of every file, sorted bytewise —
    /// `meshtastic-web-build.sh`'s `.tree` file hash ([`bundle_tree_sha256`]).
    pub tree_sha256: String,
}

/// `[stores]` (Layer 8 §13.6 (5)): the schema version of each store the release writes, `None` for
/// one the manifest does not name (module doc).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct StoreVersions {
    /// `fabric/store.db`.
    pub fabric: Option<u32>,
    /// `node/state.db`.
    pub node_state: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ChannelManifest {
    pub manifest_version: u32,
    date: Calver,
    channel: String,
    release: Calver,
    min_upgrade_from: Calver,
    packages: Vec<Package>,
    payloads: Vec<PinnedArtifact>, // name = target triple
    termux_apks: Vec<PinnedArtifact>,
    termux_debs: Vec<PinnedArtifact>,
    platform_tools: Option<PinnedArtifact>,
    rns_lock: PinnedArtifact,
    kb: PinnedArtifact,
    keychain: Vec<KeyEntry>,
    bundles: Vec<Bundle>,
    presence_lock: Option<PinnedArtifact>,
    stores: StoreVersions,
    /// The keychain generation `parse_verified` reached from the compiled key and
    /// verified the manifest under (§9.5 T2); `None` on a bare `parse`.
    trusted_generation: Option<u32>,
}

/// Where the T2 walk ended (§9.5): the generation the manifest must verify under.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reached {
    /// The highest generation reached (0 when the keychain does not list the
    /// compiled key).
    generation: u32,
    /// That generation's key, as the base64 `RW…` line.
    pubkey: String,
    /// How many leading keychain entries the walk covers (0 when the keychain does
    /// not list the compiled key; else the generation reached + 1).
    covered: usize,
    /// Why the walk stopped before the end of the listed keychain, if it did.
    stopped: Option<String>,
}

// ---------- raw serde layer ----------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    #[serde(rename = "manifest-version")]
    manifest_version: u32,
    date: String,
    channel: String,
    release: String,
    #[serde(rename = "min-upgrade-from")]
    min_upgrade_from: String,
    #[serde(default)]
    pkg: BTreeMap<String, RawPkg>,
    #[serde(default)]
    payload: BTreeMap<String, RawArtifact>,
    #[serde(default)]
    apk: BTreeMap<String, RawArtifact>,
    #[serde(default, rename = "platform-tools")]
    platform_tools: Option<RawArtifact>,
    #[serde(default, rename = "deb")]
    debs: Vec<RawDeb>,
    #[serde(rename = "rns-lock")]
    rns_lock: RawArtifact,
    kb: RawArtifact,
    #[serde(default)]
    keychain: Vec<RawKeyEntry>,
    #[serde(default)]
    bundle: BTreeMap<String, RawBundle>,
    #[serde(default, rename = "presence-lock")]
    presence_lock: Option<RawArtifact>,
    #[serde(default)]
    stores: StoreVersions,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPkg {
    target: BTreeMap<String, RawArtifact>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct RawArtifact {
    url: String,
    sha256: String,
    size: u64,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct RawBundle {
    url: String,
    sha256: String,
    size: u64,
    #[serde(rename = "tree-sha256")]
    tree_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDeb {
    name: String,
    url: String,
    sha256: String,
    size: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKeyEntry {
    generation: u32,
    pubkey: String,
    signature_by_previous: Option<String>,
}

// ---------- validation ----------

fn validate_sha256(field: &str, sha: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        sha.len() == 64
            && sha
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "{field}: sha256 must be 64 lowercase hex chars, got {sha:?}"
    );
    Ok(())
}

fn validate_url(field: &str, url: &str) -> anyhow::Result<()> {
    // Production pins are https (GitHub Releases + own-domain mirror); http is
    // tolerated so loopback fixture servers can be used in tests.
    anyhow::ensure!(
        url.starts_with("https://") || url.starts_with("http://"),
        "{field}: url must be http(s), got {url:?}"
    );
    Ok(())
}

/// A bundle name is one plain path component (`panels/<name>/`): 1–64 of
/// `[a-z0-9._-]`, starting with a letter or digit (so never `.`, `..` or a path).
fn validate_bundle_name(field: &str, name: &str) -> anyhow::Result<()> {
    let first_ok = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    anyhow::ensure!(
        first_ok
            && name.len() <= BUNDLE_NAME_MAX
            && name.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')
            }),
        "{field}: a bundle name must be 1-{BUNDLE_NAME_MAX} of [a-z0-9._-] starting with a letter or digit"
    );
    Ok(())
}

fn artifact(name: String, field: &str, raw: RawArtifact) -> anyhow::Result<PinnedArtifact> {
    validate_url(field, &raw.url)?;
    validate_sha256(field, &raw.sha256)?;
    anyhow::ensure!(raw.size > 0, "{field}: size must be > 0");
    Ok(PinnedArtifact {
        name,
        url: raw.url,
        sha256: raw.sha256,
        size: raw.size,
    })
}

impl ChannelManifest {
    /// Parse (within [`MANIFEST_MAX_BYTES`], [`MANIFEST_MAX_MARKS`] and `util::toml_text`'s
    /// nesting, with no dotted key, all checked first) and structurally validate. Does NOT verify
    /// the signature — see `parse_verified` for the contractual chain.
    pub fn parse(toml_str: &str) -> anyhow::Result<Self> {
        let raw: RawManifest =
            toml_text::read(toml_str, Limits::of(MANIFEST_MAX_BYTES, MANIFEST_MAX_MARKS))
                .map_err(|e| anyhow::anyhow!("manifest TOML: {e}"))?;
        anyhow::ensure!(
            raw.manifest_version == 1,
            "unsupported manifest-version {}",
            raw.manifest_version
        );
        anyhow::ensure!(!raw.channel.is_empty(), "channel must not be empty");

        let date =
            Calver::from_str(&raw.date).map_err(|e| anyhow::anyhow!("manifest date: {e}"))?;
        let release =
            Calver::from_str(&raw.release).map_err(|e| anyhow::anyhow!("manifest release: {e}"))?;
        let min_upgrade_from = Calver::from_str(&raw.min_upgrade_from)
            .map_err(|e| anyhow::anyhow!("manifest min-upgrade-from: {e}"))?;

        let mut packages = Vec::new();
        // Open names (module doc): an unknown package parses and only its pin is
        // validated; `binary_for` / `meshmud_for` select by name.
        for (pkg_name, pkg) in &raw.pkg {
            for (target, art) in &pkg.target {
                let field = format!("pkg.{pkg_name}.target.{target}");
                let artifact = artifact(pkg_name.clone(), &field, art.clone())?;
                packages.push(Package {
                    name: pkg_name.clone(),
                    target: target.clone(),
                    artifact,
                });
            }
        }
        anyhow::ensure!(!packages.is_empty(), "manifest ships no pkg entries");

        let mut payloads = Vec::new();
        for (triple, art) in &raw.payload {
            payloads.push(artifact(
                triple.clone(),
                &format!("payload.{triple}"),
                art.clone(),
            )?);
        }
        anyhow::ensure!(!payloads.is_empty(), "manifest ships no payload entries");

        // Layer 5 §14: meshmud rides inside its target's payload next to `bin/111`.
        for p in packages.iter().filter(|p| p.name == MESHMUD_PACKAGE) {
            anyhow::ensure!(
                packages
                    .iter()
                    .any(|q| q.name == "111" && q.target == p.target),
                "pkg.meshmud.target.{}: no `111` binary for that target",
                p.target
            );
            anyhow::ensure!(
                payloads.iter().any(|q| q.name == p.target),
                "pkg.meshmud.target.{}: no payload for that target (meshmud rides inside it)",
                p.target
            );
        }

        let mut bundles = Vec::new();
        for (name, raw_bundle) in &raw.bundle {
            let field = format!("bundle.{name}");
            // Open names (module doc), but each one names `panels/<name>/`.
            validate_bundle_name(&field, name)?;
            validate_sha256(&format!("{field}.tree-sha256"), &raw_bundle.tree_sha256)?;
            let artifact = artifact(
                name.clone(),
                &field,
                RawArtifact {
                    url: raw_bundle.url.clone(),
                    sha256: raw_bundle.sha256.clone(),
                    size: raw_bundle.size,
                },
            )?;
            bundles.push(Bundle {
                artifact,
                tree_sha256: raw_bundle.tree_sha256.clone(),
            });
        }
        let presence_lock = raw
            .presence_lock
            .map(|r| artifact("meshtastic-presence-lock.txt".into(), "presence-lock", r))
            .transpose()?;

        let mut termux_apks = Vec::new();
        for (name, art) in &raw.apk {
            termux_apks.push(artifact(name.clone(), &format!("apk.{name}"), art.clone())?);
        }

        let mut termux_debs = Vec::new();
        for deb in &raw.debs {
            anyhow::ensure!(!deb.name.is_empty(), "deb entry with empty name");
            termux_debs.push(artifact(
                deb.name.clone(),
                &format!("deb {}", deb.name),
                RawArtifact {
                    url: deb.url.clone(),
                    sha256: deb.sha256.clone(),
                    size: deb.size,
                },
            )?);
        }

        let rns_lock = artifact("rns-lock.txt".into(), "rns-lock", raw.rns_lock.clone())?;
        let kb = artifact("kb".into(), "kb", raw.kb.clone())?;
        let platform_tools = raw
            .platform_tools
            .map(|r| artifact("platform-tools".into(), "platform-tools", r))
            .transpose()?;

        anyhow::ensure!(
            raw.keychain.len() <= KEYCHAIN_MAX,
            "keychain carries {} generations (at most {KEYCHAIN_MAX})",
            raw.keychain.len()
        );
        let mut keychain = Vec::new();
        for (i, entry) in raw.keychain.iter().enumerate() {
            anyhow::ensure!(
                entry.generation as usize == i,
                "keychain generations must be consecutive from 0: entry {i} claims {}",
                entry.generation
            );
            if i == 0 {
                anyhow::ensure!(
                    entry.signature_by_previous.is_none(),
                    "keychain generation 0 (root) must not carry signature_by_previous"
                );
            } else {
                anyhow::ensure!(
                    entry.signature_by_previous.is_some(),
                    "keychain generation {} lacks signature_by_previous",
                    entry.generation
                );
            }
            keychain.push(KeyEntry {
                generation: entry.generation,
                pubkey: entry.pubkey.clone(),
                signature_by_previous: entry.signature_by_previous.clone(),
            });
        }

        Ok(ChannelManifest {
            manifest_version: raw.manifest_version,
            date,
            channel: raw.channel,
            release,
            min_upgrade_from,
            packages,
            payloads,
            termux_apks,
            termux_debs,
            platform_tools,
            rns_lock,
            kb,
            keychain,
            bundles,
            presence_lock,
            stores: raw.stores,
            trusted_generation: None,
        })
    }

    /// The contractual chain (§9.5 T1, T2; S24), the one function the daemon's
    /// updater, the root helper and the installer call with the compiled key
    /// (`pubkey_b64`): sizes → parse the untrusted bytes → walk the keychain from
    /// the compiled key → verify the detached minisig over the raw bytes under the
    /// highest generation reached → the channel is [`STABLE_CHANNEL`] → the floor
    /// (release, manifest date, and the generation reached ≥ the floor's
    /// generation). Only the Ok result may be trusted; its keychain is cut to the
    /// generations the walk reached (module doc, "Trust").
    pub fn parse_verified(
        toml_bytes: &[u8],
        signature_b64: &str,
        pubkey_b64: &str,
        floor: &Floor,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            toml_bytes.len() <= MANIFEST_MAX_BYTES,
            "manifest is {} bytes (at most {MANIFEST_MAX_BYTES})",
            toml_bytes.len()
        );
        anyhow::ensure!(
            signature_b64.len() <= SIGNATURE_MAX_BYTES,
            "manifest signature is {} bytes (at most {SIGNATURE_MAX_BYTES})",
            signature_b64.len()
        );
        let compiled = minisign_verify::PublicKey::from_base64(pubkey_b64.trim())
            .map_err(|e| anyhow::anyhow!("invalid compiled-in minisign public key: {e}"))?;

        // 1. Parse the untrusted bytes (nothing inside is trusted yet).
        let text =
            std::str::from_utf8(toml_bytes).map_err(|_| anyhow::anyhow!("manifest not UTF-8"))?;
        let mut m = Self::parse(text)?;

        // 2. Walk the keychain from the compiled key.
        let reached = walk_keychain(&m.keychain, &compiled, pubkey_b64.trim());

        // 3. The minisig under the highest generation reached.
        crate::minisign::verify_detached(toml_bytes, signature_b64, &reached.pubkey).map_err(
            |e| {
                let why = reached
                    .stopped
                    .as_deref()
                    .map(|w| format!("; the keychain walk stopped: {w}"))
                    .unwrap_or_default();
                anyhow::anyhow!(
                    "manifest does not verify under keychain generation {}, the highest reached \
                     from the compiled key{why}: {e:#}",
                    reached.generation
                )
            },
        )?;

        // 4. The channel asked for (T1), then the floor (T2) at the generation reached.
        anyhow::ensure!(
            m.channel == STABLE_CHANNEL,
            "manifest channel {:?} is not the channel asked for ({STABLE_CHANNEL:?})",
            m.channel
        );
        m.keychain.truncate(reached.covered);
        m.trusted_generation = Some(reached.generation);
        m.check_floor(floor)?;
        Ok(m)
    }

    pub fn date(&self) -> Calver {
        self.date
    }
    pub fn channel(&self) -> &str {
        &self.channel
    }
    pub fn release(&self) -> Calver {
        self.release
    }
    pub fn min_upgrade_from(&self) -> Calver {
        self.min_upgrade_from
    }
    pub fn packages(&self) -> &[Package] {
        &self.packages
    }
    pub fn payloads(&self) -> &[PinnedArtifact] {
        &self.payloads
    }
    pub fn termux_apks(&self) -> &[PinnedArtifact] {
        &self.termux_apks
    }
    pub fn termux_debs(&self) -> &[PinnedArtifact] {
        &self.termux_debs
    }
    /// Google platform-tools zip pin for the adb fallback (absent ⇒ fallback
    /// unavailable, phone flow requires a distro adb).
    pub fn platform_tools(&self) -> Option<&PinnedArtifact> {
        self.platform_tools.as_ref()
    }
    pub fn rns_lock(&self) -> &PinnedArtifact {
        &self.rns_lock
    }
    pub fn kb(&self) -> &PinnedArtifact {
        &self.kb
    }
    /// The keychain entries. On a `parse_verified` result only the entries up to
    /// the generation reached from the compiled key (§9.5 T2); on a bare `parse`
    /// every listed entry, unverified.
    pub fn keychain(&self) -> &[KeyEntry] {
        &self.keychain
    }

    /// The generation `parse_verified` verified this manifest under (§9.5 T2);
    /// `None` on a bare `parse`.
    pub fn trusted_generation(&self) -> Option<u32> {
        self.trusted_generation
    }

    /// Release payload tarball for a target triple, if shipped.
    pub fn payload_for(&self, target_triple: &str) -> Option<&PinnedArtifact> {
        self.payloads.iter().find(|p| p.name == target_triple)
    }

    /// The `111` binary package for a target triple, if shipped.
    pub fn binary_for(&self, target_triple: &str) -> Option<&Package> {
        self.packages
            .iter()
            .find(|p| p.name == "111" && p.target == target_triple)
    }

    /// The `meshmud` binary for a target triple, if this release ships one
    /// (Layer 5 §14; absent ⇒ the node reports meshmud honestly absent).
    pub fn meshmud_for(&self, target_triple: &str) -> Option<&Package> {
        self.packages
            .iter()
            .find(|p| p.name == MESHMUD_PACKAGE && p.target == target_triple)
    }

    /// Static panel bundles this release ships (Layer 5 §13).
    pub fn bundles(&self) -> &[Bundle] {
        &self.bundles
    }

    /// One bundle by name (`meshtastic-web`).
    pub fn bundle(&self, name: &str) -> Option<&Bundle> {
        self.bundles.iter().find(|b| b.artifact.name == name)
    }

    /// The presence venv lock (Layer 5 §14), if this release ships the reader.
    pub fn presence_lock(&self) -> Option<&PinnedArtifact> {
        self.presence_lock.as_ref()
    }

    /// The store schema versions this release writes (Layer 8 §13.6 (5)); like every pin, trusted
    /// only on what [`ChannelManifest::parse_verified`] returned.
    pub fn stores(&self) -> StoreVersions {
        self.stores
    }

    /// Cross-check an extracted payload tree (`releases/<ver>/` or a staging
    /// `tree/`) for `target_triple` against this manifest's Layer 5 pins
    /// (`os/5-messaging/README.md` §19 L1). Fails closed both ways: a pinned asset
    /// must be present with exactly the pinned bytes, and an asset the manifest
    /// does not pin must not be in the tree.
    ///
    /// - `bin/meshmud`: a regular file whose size and sha256 equal
    ///   `pkg.meshmud.target.<triple>`; absent when that pin is absent.
    /// - `panels/<name>/`: a real directory whose [`bundle_tree_sha256`] equals
    ///   `bundle.<name>.tree-sha256` (every file is covered, so an extra, missing
    ///   or altered file fails) for every pinned bundle, known to this binary or
    ///   not; nothing under `panels/` that is not pinned.
    /// - `share/meshtastic-presence/meshtastic-presence-lock.txt`: size and sha256
    ///   equal `presence-lock`; absent when that pin is absent.
    ///
    /// Never a link anywhere on the way: every component between `tree` and each
    /// target (`bin`, `share`, `share/meshtastic-presence`, `panels`,
    /// `panels/<name>`) is `lstat`ed and must be a real directory, so a linked
    /// parent can neither supply the pinned bytes nor hide an unpinned asset
    /// (payloads are plain trees: `safe_unpack` refuses link entries too).
    /// `panels` itself is checked before any bundle is hashed. `tree` itself may
    /// be reached through a link (`current/`).
    ///
    /// Called right after `daemon::updater::stage::verify_tree` (which checks the
    /// tree against the payload's own `share/payload.manifest`) by the root
    /// helper, the installer and the updater (module doc).
    pub fn verify_layer5_tree(&self, tree: &Path, target_triple: &str) -> anyhow::Result<()> {
        match self.meshmud_for(target_triple) {
            Some(pkg) => check_pinned_file(tree, layer5::MESHMUD_BIN, &pkg.artifact)?,
            None => ensure_absent(
                tree,
                layer5::MESHMUD_BIN,
                &format!(
                    "payload carries {} but the manifest pins no meshmud for {target_triple}",
                    layer5::MESHMUD_BIN
                ),
            )?,
        }

        let panels = match lstat_beneath(tree, layer5::PANELS_DIR)? {
            None => None,
            Some(meta) if meta.file_type().is_dir() => Some(tree.join(layer5::PANELS_DIR)),
            Some(_) => anyhow::bail!(
                "payload {} is not a directory (links are refused)",
                layer5::PANELS_DIR
            ),
        };
        for b in &self.bundles {
            let rel = format!("{}/{}", layer5::PANELS_DIR, b.artifact.name);
            let Some(panels) = &panels else {
                anyhow::bail!(
                    "payload lacks pinned bundle {rel}/: no {} directory",
                    layer5::PANELS_DIR
                );
            };
            let dir = panels.join(&b.artifact.name);
            let meta = std::fs::symlink_metadata(&dir)
                .map_err(|e| anyhow::anyhow!("payload lacks pinned bundle {rel}/: {e}"))?;
            anyhow::ensure!(
                meta.file_type().is_dir(),
                "payload {rel} is not a directory (links are refused)"
            );
            let got = bundle_tree_sha256(&dir)?;
            anyhow::ensure!(
                got == b.tree_sha256,
                "bundle {rel}/ tree hash {got} != manifest tree-sha256 {}",
                b.tree_sha256
            );
        }
        if let Some(panels) = &panels {
            for entry in std::fs::read_dir(panels)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                anyhow::ensure!(
                    self.bundle(&name).is_some(),
                    "payload carries {}/{name} but the manifest pins no such bundle",
                    layer5::PANELS_DIR
                );
            }
        }

        match &self.presence_lock {
            Some(pin) => check_pinned_file(tree, layer5::PRESENCE_LOCK, pin)?,
            None => ensure_absent(
                tree,
                layer5::PRESENCE_LOCK,
                &format!(
                    "payload carries {} but the manifest pins no presence-lock",
                    layer5::PRESENCE_LOCK
                ),
            )?,
        }
        Ok(())
    }

    /// Refuse anything below the floor (anti-replay; replayed old-but-valid
    /// signatures included). Compares release, manifest date, and the keychain
    /// generation against the stored floor: the generation reached from the
    /// compiled key on a `parse_verified` result (§9.5 T2), else the keychain's
    /// maximum listed generation.
    pub fn check_floor(&self, floor: &Floor) -> anyhow::Result<()> {
        let max_gen = self.trusted_generation.unwrap_or_else(|| {
            self.keychain
                .iter()
                .map(|k| k.generation)
                .max()
                .unwrap_or(0)
        });
        anyhow::ensure!(
            !floor.refuses(&self.release, &self.date, max_gen),
            "refusing downgrade: this node has had release {} (manifest of {}, signing key {}), and this is release {} \
             (manifest of {}, signing key {})",
            floor.highest_release,
            floor.highest_manifest_date,
            floor.highest_keychain_generation,
            self.release,
            self.date,
            max_gen
        );
        Ok(())
    }
}

/// The §9.5 T2 walk over a parsed (still untrusted) keychain. The compiled key
/// anchors the first entry whose `pubkey` decodes to it; each next entry counts only
/// if its `pubkey` decodes and its `signature_by_previous` verifies over the exact
/// bytes of that `pubkey` string under the previous entry's key; the first broken
/// link ends the walk. No listed anchor ⇒ the compiled key alone, as generation 0.
/// Never fails: an unreachable generation only lowers what the manifest must
/// verify under. Generations are consecutive from 0 (checked by `parse`), so an
/// entry's index is its generation.
fn walk_keychain(
    keychain: &[KeyEntry],
    compiled: &minisign_verify::PublicKey,
    compiled_b64: &str,
) -> Reached {
    let decodes_to_compiled = |e: &KeyEntry| {
        minisign_verify::PublicKey::from_base64(&e.pubkey).is_ok_and(|k| &k == compiled)
    };
    let Some(anchor) = keychain.iter().position(decodes_to_compiled) else {
        return Reached {
            generation: 0,
            pubkey: compiled_b64.to_string(),
            covered: 0,
            stopped: (!keychain.is_empty())
                .then(|| "the keychain does not list the compiled key".to_string()),
        };
    };
    let mut at = anchor;
    let mut stopped = None;
    for next in &keychain[anchor + 1..] {
        let prev = &keychain[at];
        let link_ok = minisign_verify::PublicKey::from_base64(&next.pubkey).is_ok()
            && next.signature_by_previous.as_deref().is_some_and(|sig| {
                crate::minisign::verify_detached(next.pubkey.as_bytes(), sig, &prev.pubkey).is_ok()
            });
        if !link_ok {
            stopped = Some(format!(
                "generation {}'s signature_by_previous does not verify under generation {}",
                next.generation, prev.generation
            ));
            break;
        }
        at += 1;
    }
    Reached {
        generation: keychain[at].generation,
        pubkey: keychain[at].pubkey.clone(),
        covered: at + 1,
        stopped,
    }
}

/// `lstat` of `tree/<rel>` (`rel` is `/`-separated) without following a link on
/// the way: every parent component below `tree` must be a real directory — a
/// link or any other kind of file there is refused — and the last component is
/// `lstat`ed, never followed. `None` when the last component, or a parent, does
/// not exist.
fn lstat_beneath(tree: &Path, rel: &str) -> anyhow::Result<Option<std::fs::Metadata>> {
    let parts: Vec<&str> = rel.split('/').collect();
    let mut path = tree.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        let shown = parts[..=i].join("/");
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => anyhow::bail!("payload {shown} unreadable: {e}"),
        };
        if i + 1 == parts.len() {
            return Ok(Some(meta));
        }
        anyhow::ensure!(
            !meta.file_type().is_symlink(),
            "payload {shown} is a link (payloads are plain trees; links are refused)"
        );
        anyhow::ensure!(
            meta.file_type().is_dir(),
            "payload {shown} is not a directory"
        );
    }
    Ok(None)
}

/// A pinned regular file in a payload tree: no link on the way or at the end,
/// exact size, exact sha256.
fn check_pinned_file(tree: &Path, rel: &str, pin: &PinnedArtifact) -> anyhow::Result<()> {
    let meta =
        lstat_beneath(tree, rel)?.ok_or_else(|| anyhow::anyhow!("payload lacks pinned {rel}"))?;
    anyhow::ensure!(
        meta.file_type().is_file(),
        "payload {rel} is not a regular file (links are refused)"
    );
    anyhow::ensure!(
        meta.len() == pin.size,
        "payload {rel} size {} != manifest {}",
        meta.len(),
        pin.size
    );
    let got = crate::util::hash::sha256_file(&tree.join(rel))?;
    anyhow::ensure!(
        got == pin.sha256,
        "payload {rel} sha256 {got} != manifest {}",
        pin.sha256
    );
    Ok(())
}

/// Nothing (not even a dangling link) at `tree/<rel>`, and no link on the way.
fn ensure_absent(tree: &Path, rel: &str, why: &str) -> anyhow::Result<()> {
    match lstat_beneath(tree, rel)? {
        None => Ok(()),
        Some(_) => anyhow::bail!("{why}"),
    }
}

/// The bundle hash (Layer 5 §13): sha256 of the listing `"<sha256>␠␠<relpath>\n"`
/// for every regular file under `dir`, relpaths `/`-separated and sorted bytewise —
/// byte-identical to `meshtastic-web-build.sh`'s `.tree` file
/// (`find . -type f | LC_ALL=C sort | xargs sha256sum`, `./` stripped), whose hash
/// is `WEB_TREE_SHA256`. Fails closed on links and special files (the build script
/// refuses them too), on names that are not UTF-8 or that `sha256sum` would escape
/// (`\`, newline, carriage return), and beyond 65 536 files or 32 levels.
pub fn bundle_tree_sha256(dir: &Path) -> anyhow::Result<String> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    walk_bundle(dir, "", 0, &mut files)?;
    files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut listing = String::new();
    for (rel, path) in &files {
        listing.push_str(&crate::util::hash::sha256_file(path)?);
        listing.push_str("  ");
        listing.push_str(rel);
        listing.push('\n');
    }
    Ok(crate::util::hash::sha256_bytes(listing.as_bytes()))
}

fn walk_bundle(
    dir: &Path,
    prefix: &str,
    depth: usize,
    out: &mut Vec<(String, PathBuf)>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        depth <= BUNDLE_MAX_DEPTH,
        "bundle nests deeper than {BUNDLE_MAX_DEPTH} levels at {prefix}"
    );
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let os_name = entry.file_name();
        let name = os_name
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("bundle file name is not UTF-8 under {prefix:?}"))?;
        anyhow::ensure!(
            !name.contains(['\\', '\n', '\r']),
            "bundle file name {name:?} would be escaped by sha256sum"
        );
        let rel = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry.file_type()?; // never follows links
        if kind.is_dir() {
            walk_bundle(&entry.path(), &rel, depth + 1, out)?;
        } else if kind.is_file() {
            anyhow::ensure!(
                out.len() < BUNDLE_MAX_FILES,
                "bundle holds more than {BUNDLE_MAX_FILES} files"
            );
            out.push((rel, entry.path()));
        } else {
            anyhow::bail!("bundle entry {rel} is a link or special file");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // Known-answer + tamper tests live in tests/manifest_parse.rs against the
    // committed fixture (tests/fixtures/manifest/channel-111-stable.toml); the
    // Layer 5 entries in tests/manifest_layer5.rs; the §9.5 T1/T2 refusals in
    // tests/manifest_trust.rs. Here: the walk itself and the pre-parse caps.
    use super::*;

    const CANONICAL: &str = include_str!("../tests/fixtures/manifest/channel-111-stable.toml");
    const GEN1: &str = include_str!("../tests/fixtures/l7-L1/gen1/channel-111-stable.toml");
    const GEN2_BROKEN: &str =
        include_str!("../tests/fixtures/l7-L1/gen2-broken/channel-111-stable.toml");
    const UNLISTED: &str =
        include_str!("../tests/fixtures/l7-L1/unlisted-root/channel-111-stable.toml");
    const TEST_PUB: &str = include_str!("../tests/fixtures/minisign/test.pub");
    const GEN1_PUB: &str = include_str!("../tests/fixtures/l7-L1/gen1.pub");
    const OTHER_PUB: &str = include_str!("../tests/fixtures/minisign/other.pub");

    fn key_line(pub_file: &str) -> &str {
        pub_file.lines().last().unwrap().trim()
    }

    fn walk(toml: &str, pub_file: &str) -> Reached {
        let m = ChannelManifest::parse(toml).unwrap();
        let b64 = key_line(pub_file);
        let key = minisign_verify::PublicKey::from_base64(b64).unwrap();
        walk_keychain(m.keychain(), &key, b64)
    }

    #[test]
    fn placeholder_link_ends_the_chain_at_the_anchor() {
        let r = walk(CANONICAL, TEST_PUB);
        assert_eq!((r.generation, r.covered), (0, 1));
        assert_eq!(r.pubkey, key_line(TEST_PUB));
        assert!(r.stopped.unwrap().contains("generation 1"));
    }

    #[test]
    fn valid_link_reaches_generation_one() {
        let r = walk(GEN1, TEST_PUB);
        assert_eq!((r.generation, r.covered, r.stopped), (1, 2, None));
        assert_eq!(r.pubkey, key_line(GEN1_PUB));
    }

    #[test]
    fn a_newer_binary_anchors_at_its_own_generation() {
        let r = walk(GEN1, GEN1_PUB);
        assert_eq!((r.generation, r.covered, r.stopped), (1, 2, None));
    }

    #[test]
    fn broken_second_link_stops_at_generation_one() {
        let r = walk(GEN2_BROKEN, TEST_PUB);
        assert_eq!((r.generation, r.covered), (1, 2));
        assert!(r.stopped.unwrap().contains("generation 2"));
    }

    #[test]
    fn unlisted_compiled_key_stands_alone_as_generation_zero() {
        let r = walk(UNLISTED, TEST_PUB);
        assert_eq!((r.generation, r.covered), (0, 0));
        assert_eq!(r.pubkey, key_line(TEST_PUB));
        // An unrelated compiled key reaches nothing either.
        let r = walk(GEN1, OTHER_PUB);
        assert_eq!((r.generation, r.covered), (0, 0));
        assert_eq!(r.pubkey, key_line(OTHER_PUB));
    }

    #[test]
    fn empty_keychain_is_the_compiled_key_alone() {
        let text = UNLISTED.split("[[keychain]]").next().unwrap();
        let r = walk(text, TEST_PUB);
        assert_eq!((r.generation, r.covered, r.stopped), (0, 0, None));
    }

    #[test]
    fn oversize_inputs_are_refused_before_parse() {
        let floor = Floor::initial();
        let big = vec![b'x'; MANIFEST_MAX_BYTES + 1];
        let e = ChannelManifest::parse_verified(&big, "", key_line(TEST_PUB), &floor)
            .unwrap_err()
            .to_string();
        assert!(e.contains("at most"), "{e}");
        let sig = "x".repeat(SIGNATURE_MAX_BYTES + 1);
        let e = ChannelManifest::parse_verified(GEN1.as_bytes(), &sig, key_line(TEST_PUB), &floor)
            .unwrap_err()
            .to_string();
        assert!(e.contains("signature is"), "{e}");
    }

    /// Anyone can serve a manifest, and it is parsed before its signature is checked: what the
    /// parser would take 363 MB for is refused by a count, unread.
    #[test]
    fn a_manifest_of_too_many_or_of_dotted_keys_is_refused_before_the_parse() {
        let verify = |text: &str| {
            assert!(text.len() <= MANIFEST_MAX_BYTES);
            ChannelManifest::parse_verified(
                text.as_bytes(),
                "",
                key_line(TEST_PUB),
                &Floor::initial(),
            )
            .unwrap_err()
            .to_string()
        };
        // none is TOML to its end: a count refused it, not the parser
        let many: String = (0..36_000)
            .map(|i| format!("a{i}.b.c.d.e.f.g.h=1\n"))
            .collect();
        for text in [
            many + "]",
            "a = 1\n".repeat(MANIFEST_MAX_MARKS + 1) + "]",
            "[[deb]]\n".repeat(MANIFEST_MAX_MARKS) + "]",
            format!("a = [{}", "1,".repeat(500_000)),
        ] {
            let e = verify(&text);
            assert!(e.ends_with("more keys and values than it may hold"), "{e}");
        }
        let e = verify(&format!("{CANONICAL}\n[x]\na.b = 1\n]"));
        assert!(e.contains("a dotted key"), "{e}");
        let e = verify(&format!("{CANONICAL}\nx = {}", "[".repeat(1_000)));
        assert!(e.ends_with("nested too deeply"), "{e}");
    }

    /// A full keychain and more targets and packages than any release ships.
    #[test]
    fn a_manifest_far_larger_than_a_release_is_within_the_marks() {
        let pin = format!(
            "url = \"https://x/y\"\nsha256 = \"{}\"\nsize = 1\n",
            "a".repeat(64)
        );
        let mut text = UNLISTED.split("[[keychain]]").next().unwrap().to_string();
        for i in 0..100 {
            text += &format!("[pkg.111.target.t{i}]\n{pin}[payload.t{i}]\n{pin}");
            text += &format!("[[deb]]\nname = \"d{i}\"\n{pin}[bundle.b{i}]\n{pin}");
            text += &format!("tree-sha256 = \"{}\"\n", "a".repeat(64));
        }
        for g in 0..KEYCHAIN_MAX {
            text += &format!("[[keychain]]\ngeneration = {g}\npubkey = \"RWx\"\n");
            if g > 0 {
                text += "signature_by_previous = \"x\"\n";
            }
        }
        let m = ChannelManifest::parse(&text).unwrap();
        assert_eq!(m.keychain().len(), KEYCHAIN_MAX);
        assert!(m.payloads().len() >= 100);
    }

    #[test]
    fn the_stores_table_is_optional_open_and_signed() {
        let with = |table: &str| ChannelManifest::parse(&format!("{GEN1}\n{table}"));
        let none = StoreVersions::default();
        assert_eq!(ChannelManifest::parse(GEN1).unwrap().stores(), none);
        for (table, fabric, node_state) in [
            ("[stores]", None, None),
            ("[stores]\nfabric = 6", Some(6), None),
            ("[stores]\nfabric = 6\nnode_state = 2", Some(6), Some(2)),
            (
                "[stores]\nnode_state = 2\nmaps = \"9\"\n[stores.more]\nx = 1",
                None,
                Some(2),
            ),
        ] {
            let read = with(table).unwrap().stores();
            assert_eq!((read.fabric, read.node_state), (fabric, node_state));
        }
        for bad in [
            "stores = 6",
            "[stores]\nfabric = -1",
            "[stores]\nfabric = 4294967296",
            "[stores]\nfabric = 99999999999999999999",
            "[stores]\nnode_state = \"2\"",
            "[stores]\nnode_state = 1.5",
            "[stores]\nfabric = 6\nfabric = 5",
        ] {
            // `stores = 6` has to stand before the first table
            let e = match bad.starts_with('[') {
                true => with(bad),
                false => ChannelManifest::parse(&format!("{bad}\n{GEN1}")),
            };
            assert!(e.is_err(), "{bad}");
        }
        // A table the signature does not cover is not read.
        let sig = include_str!("../tests/fixtures/l7-L1/gen1/channel-111-stable.toml.minisig");
        let read = |toml: &str| {
            let key = key_line(TEST_PUB);
            ChannelManifest::parse_verified(toml.as_bytes(), sig, key, &Floor::initial())
        };
        read(GEN1).unwrap();
        let e = read(&format!("{GEN1}\n[stores]\nfabric = 1\n")).unwrap_err();
        assert!(e.to_string().contains("does not verify"), "{e}");
    }

    #[test]
    fn invalid_compiled_key_is_refused() {
        let e = ChannelManifest::parse_verified(GEN1.as_bytes(), "", "garbage", &Floor::initial())
            .unwrap_err()
            .to_string();
        assert!(e.contains("compiled-in"), "{e}");
    }

    #[test]
    fn keychain_longer_than_the_cap_does_not_parse() {
        let head = UNLISTED.split("[[keychain]]").next().unwrap();
        let mut text = head.to_string();
        for g in 0..=KEYCHAIN_MAX {
            text.push_str(&format!(
                "[[keychain]]\ngeneration = {g}\npubkey = \"RWx\"\n{}\n",
                if g == 0 {
                    ""
                } else {
                    "signature_by_previous = \"x\""
                }
            ));
        }
        let e = ChannelManifest::parse(&text).unwrap_err().to_string();
        assert!(e.contains("at most"), "{e}");
    }
}
