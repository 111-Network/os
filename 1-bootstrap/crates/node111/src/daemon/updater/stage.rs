//! Payload staging: verify tarball pin → extract to `state/staging/<ver>.tmp` →
//! verify the extracted tree against `share/payload.manifest` → fsync → rename
//! → drop `state/update-request.json`. The daemon's staging area is the ONLY
//! place it may write; promotion to releases/ is the root helper's job (D12).
//!
//! The whole fetch–stage–request sequence runs under [`StagingLock`]
//! (`state/staging.lock`, Layer 7 §9.2, S1), so the daemon's check and a
//! `111 update --from` run never write `state/staging/<ver>/` or the request
//! file at the same time.
//!
//! **The bound before all that** (Layer 8 §13.6 (5), row L5): a release that
//! migrates a store is staged only when this node can keep the store's rollback
//! copy meanwhile, or a human let it go ([`CopyBound`]).

use crate::calver::Calver;
use crate::daemon::fabric::{disk_space, FABRIC_DIR};
use crate::daemon::relay::consent;
use crate::daemon::state;
use crate::daemon::storage::settings::{self, StorageStore, UpdateWithoutCopy};
use crate::manifest::{PinnedArtifact, StoreVersions};
use crate::probation::PROBATION_SECS;
use flate2::read::GzDecoder;
use mesh111::store as mesh_store;
use std::cell::{Cell, OnceCell};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

/// The lock file's name under `state/` (Layer 7 §9.2, S1; §18).
pub const STAGING_LOCK: &str = "staging.lock";

/// How [`StagingLock::acquire`] treats a lock another run holds (§9.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockWait {
    /// Block until it is free: the daemon's loop, inside its `spawn_blocking`.
    Wait,
    /// Return [`LockTake::Held`] at once: `111 update --from` (exit 75, L4).
    NoWait,
}

/// The result of [`StagingLock::acquire`].
#[derive(Debug)]
pub enum LockTake {
    Taken(StagingLock),
    /// Another run (the daemon's check, or a `--from` run) holds the lock.
    Held,
}

/// `state/staging.lock`: an exclusive `flock(2)` on a file opened `O_CLOEXEC`
/// (so no child the daemon spawns inherits it) and `O_NOFOLLOW` (a planted link
/// is refused, never followed), held for the whole fetch–stage–request sequence
/// (Layer 7 §9.2, S1). Dropping it closes the descriptor, which releases the
/// lock; a crashed holder releases it the same way.
#[derive(Debug)]
pub struct StagingLock {
    _file: File,
    waited: bool,
}

impl StagingLock {
    /// `state/staging.lock` under `state_dir`.
    pub fn path(state_dir: &Path) -> PathBuf {
        state_dir.join(STAGING_LOCK)
    }

    /// Take the lock (creating the file, mode 0600, when missing).
    pub fn acquire(state_dir: &Path, wait: LockWait) -> std::io::Result<LockTake> {
        std::fs::create_dir_all(state_dir)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(Self::path(state_dir))?;
        // A non-blocking try first, so a waiting take knows it waited (the run
        // it waited for may have staged the same release: `already_requested`).
        match flock(&file, libc::LOCK_EX | libc::LOCK_NB)? {
            true => {
                return Ok(LockTake::Taken(StagingLock {
                    _file: file,
                    waited: false,
                }))
            }
            false if wait == LockWait::NoWait => return Ok(LockTake::Held),
            false => {}
        }
        flock(&file, libc::LOCK_EX)?;
        Ok(LockTake::Taken(StagingLock {
            _file: file,
            waited: true,
        }))
    }

    /// Whether this take had to wait for another holder (§9.2: the daemon's
    /// check skips re-staging what that holder just requested).
    pub fn waited(&self) -> bool {
        self.waited
    }
}

/// `flock(2)` with EINTR retried: `Ok(false)` when a `LOCK_NB` take finds the lock
/// held.
fn flock(file: &File, op: libc::c_int) -> std::io::Result<bool> {
    loop {
        // SAFETY: `file` owns a valid open descriptor for this call's duration.
        let rc = unsafe { libc::flock(file.as_raw_fd(), op) };
        if rc == 0 {
            return Ok(true);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EWOULDBLOCK) if op & libc::LOCK_NB != 0 => return Ok(false),
            _ => return Err(err),
        }
    }
}

/// What a store's rollback copy is taken to need, in seconds per GiB (§13.6 (5)): the whole file read
/// and written at the least a speed class 10 SD card is sold for, 10 MB/s written, and read at twice
/// that. Not measured on a card yet; a faster disk makes an update refused early, never late.
pub const COPY_SECS_PER_GIB: u64 = 160;

/// A store an update was refused for (§16.2 `update_refused_space`): its rollback copy does not fit
/// above the floor, or would outlast the probation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedSpace {
    pub release: Calver,
    pub store: StorageStore,
    /// The free bytes that would do: the copy's, those of a copy made beside it, and the floor.
    pub needed_bytes: u64,
    /// The copy would outlast the probation: no free space lifts the refusal.
    pub too_slow: bool,
}

/// Why [`CopyBound::judge`] refuses a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoCopy {
    /// Log-safe: this node's own paths and figures.
    pub reason: String,
    /// The stores a human may let go without their copy; none when a store or the free space could
    /// not be read, which no consent mends.
    pub stores: Vec<RefusedSpace>,
}

/// §13.6 (5)'s bound for one check, whatever number of origins it asks.
#[derive(Debug)]
pub struct CopyBound {
    secs_per_gib: u64,
    /// `update_without_copy`, read from `state/storage.json` when a store first migrates.
    consents: OnceCell<Vec<UpdateWithoutCopy>>,
    refused: Cell<bool>,
}

impl CopyBound {
    /// The bound at a copy rate: [`COPY_SECS_PER_GIB`], or a test's.
    pub fn new(secs_per_gib: u64) -> CopyBound {
        CopyBound {
            secs_per_gib,
            consents: OnceCell::new(),
            refused: Cell::new(false),
        }
    }

    /// Whether this check refused a release for a store a human may let go without its copy.
    pub fn refused(&self) -> bool {
        self.refused.get()
    }

    /// Whether this node can keep a rollback copy of every store `release` migrates: those it writes
    /// (`writes`, the verified manifest's `[stores]`) in a newer version than this build does. The
    /// copies stand beside each other, on one filesystem (§4.6): together they leave its 1 % floor
    /// free and are made inside the probation. The messages come first, so that a lack of room costs
    /// the other store its copy. A store under an accepted `update_without_copy` keeps none.
    ///
    /// Where no store migrates, no file is looked at.
    pub fn judge(&self, root: &Path, release: Calver, writes: StoreVersions) -> Result<(), NoCopy> {
        let name = release.to_string();
        let (mut kept, mut why, mut stores) = (0u64, Vec::new(), Vec::new());
        for (store, theirs, ours, dir, file) in [
            (
                StorageStore::Fabric,
                writes.fabric,
                mesh_store::schema::SCHEMA_VERSION,
                FABRIC_DIR,
                mesh_store::DB_FILE,
            ),
            (
                StorageStore::NodeState,
                writes.node_state,
                state::schema::SCHEMA_VERSION,
                state::DIR,
                state::DB_FILE,
            ),
        ] {
            let migrates = theirs.is_some_and(|v| i64::from(v) > ours);
            if !migrates || self.accepted(root, &name, store) {
                continue;
            }
            let unread = |e: std::io::Error| NoCopy {
                reason: format!(
                    "release {name} migrates {dir}/{file}, and what its rollback copy takes \
                     cannot be told: {e}"
                ),
                stores: Vec::new(),
            };
            let at = root.join(dir);
            let Some(bytes) = copy_bytes(&at, file).map_err(unread)? else {
                continue;
            };
            let disk = disk_space(&at)
                .ok_or_else(|| unread(std::io::Error::other("the free space cannot be read")))?;
            let copies = kept.saturating_add(bytes);
            let needed_bytes = copies.saturating_add(disk.floor());
            let secs = copy_secs(copies, self.secs_per_gib);
            let too_slow = secs >= PROBATION_SECS;
            if disk.free >= needed_bytes && !too_slow {
                kept = copies;
                continue;
            }
            why.push(format!(
                "release {name} migrates {dir}/{file}, and this node cannot keep a rollback copy: \
                 that takes {needed_bytes} bytes free ({} are) and {secs} s of the \
                 {PROBATION_SECS} s an update is given",
                disk.free
            ));
            stores.push(RefusedSpace {
                release,
                store,
                needed_bytes,
                too_slow,
            });
        }
        if stores.is_empty() {
            return Ok(());
        }
        self.refused.set(true);
        Err(NoCopy {
            reason: why.join("; "),
            stores,
        })
    }

    /// Whether a human let `store` go without its copy for `release`, under the text owed now: a
    /// changed one asks again (§15.2).
    fn accepted(&self, root: &Path, release: &str, store: StorageStore) -> bool {
        let consents = self.consents.get_or_init(|| {
            settings::load(&root.join("state")).map_or_else(
                |e| {
                    eprintln!("111 updater: {e}; no store goes without its rollback copy");
                    Vec::new()
                },
                |loaded| loaded.settings.update_without_copy(),
            )
        });
        let owed = consent::hash(&without_copy_text(release, store));
        consents
            .iter()
            .any(|c| c.release == release && c.store == store && c.hash == owed)
    }
}

/// The text of the `update_without_copy` consent, verbatim (§15.2), whose hash an accepted one holds.
pub fn without_copy_text(release: &str, store: StorageStore) -> String {
    let (what, stays) = match store {
        StorageStore::Fabric => ("messages", "messages stay"),
        StorageStore::NodeState => (
            "the agent's history and repair records",
            "the agent's history and repair records stay",
        ),
    };
    format!(
        "Install {release} without a rollback copy of {what}. This node cannot keep a copy while it \
         updates: there is not enough free space, or the copy would not finish in time. If this \
         release fails, {stays} closed until the next update."
    )
}

/// The bytes the copy of the store `dir/file` takes: the file, and what its `-wal` holds, which is
/// folded in first (§13.6 (1)). `None` where there is no store to migrate. Anything but a regular
/// file is an error, as the update guard would not put its copy back.
fn copy_bytes(dir: &Path, file: &str) -> std::io::Result<Option<u64>> {
    let len = |name: &str| match std::fs::symlink_metadata(dir.join(name)) {
        Ok(m) if m.is_file() => Ok(m.len()),
        Ok(_) => Err(std::io::Error::other(format!(
            "{name} is not a regular file"
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    };
    let bytes = len(file)?.saturating_add(len(&format!("{file}-wal"))?);
    Ok(Some(bytes).filter(|b| *b > 0))
}

/// The seconds `bytes` take at `secs_per_gib`, rounded up; more than a `u64` holds is its most.
fn copy_secs(bytes: u64, secs_per_gib: u64) -> u64 {
    let secs = (u128::from(bytes) * u128::from(secs_per_gib)).div_ceil(1 << 30);
    u64::try_from(secs).unwrap_or(u64::MAX)
}

/// Extract a gzipped tarball with strict path safety: no absolute paths, no
/// `..`, no symlink/hardlink entries (payload is a plain file tree).
pub(crate) fn safe_unpack(tarball: &[u8], dest: &Path) -> anyhow::Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(tarball));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        anyhow::ensure!(
            path.components().all(|c| matches!(c, Component::Normal(_))),
            "unsafe path in payload: {}",
            path.display()
        );
        let header = entry.header();
        let kind = header.entry_type();
        anyhow::ensure!(
            kind == tar::EntryType::Regular || kind == tar::EntryType::Directory,
            "payload carries non-regular entry ({}: {:?}) — symlinks/hardlinks/devices are refused",
            path.display(),
            kind
        );
        let out = dest.join(&path);
        if kind == tar::EntryType::Directory {
            std::fs::create_dir_all(&out)?;
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mode = header.mode().unwrap_or(0o644);
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut buf)?;
            crate::util::fs::atomic_write(
                &out,
                &buf,
                if mode & 0o111 != 0 { 0o755 } else { 0o644 },
            )?;
        }
    }
    Ok(())
}

/// Verify every regular file in the extracted tree against the manifest the
/// tree itself carries (`share/payload.manifest`: `sha256␠␠relpath` lines).
pub fn verify_tree(tree: &Path) -> anyhow::Result<()> {
    let manifest = std::fs::read_to_string(tree.join("share/payload.manifest"))
        .map_err(|e| anyhow::anyhow!("payload missing share/payload.manifest: {e}"))?;
    let mut pinned = 0usize;
    for line in manifest.lines() {
        let mut parts = line.split_whitespace();
        let (Some(sha), Some(rel)) = (parts.next(), parts.next()) else {
            continue;
        };
        pinned += 1;
        let got = crate::util::hash::sha256_file(&tree.join(rel))
            .map_err(|e| anyhow::anyhow!("payload tree file unreadable ({rel}): {e}"))?;
        anyhow::ensure!(got == sha, "payload tree hash mismatch on {rel}");
    }
    anyhow::ensure!(pinned > 0, "payload manifest pins nothing");
    Ok(())
}

/// The bytes an origin gave for a payload are not the pinned ones: the origin's fault, unlike everything
/// else that can go wrong in [`stage_payload`] (a full disk, a `staging/` that cannot be written).
#[derive(Debug)]
pub struct NotThePayload(String);

impl std::fmt::Display for NotThePayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotThePayload {}

/// Stage a downloaded payload: pin-check the tarball bytes, unpack safely,
/// verify the tree, atomic rename into `staging/<ver>/`. [`NotThePayload`] when it is not the pinned one.
pub fn stage_payload(
    tarball: &[u8],
    expected: &PinnedArtifact,
    staging_root: &Path,
    version: &Calver,
) -> anyhow::Result<PathBuf> {
    let (len, size) = (tarball.len(), expected.size);
    if len as u64 != size {
        return Err(NotThePayload(format!("payload size {len} != manifest {size}")).into());
    }
    let (got, want) = (crate::util::hash::sha256_bytes(tarball), &expected.sha256);
    if got != *want {
        return Err(NotThePayload(format!("payload sha256 {got} != manifest {want}")).into());
    }

    std::fs::create_dir_all(staging_root)?;
    let tmp = staging_root.join(format!(".{version}.tmp-{}", std::process::id()));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    std::fs::create_dir(&tmp)?;

    let result = (|| -> anyhow::Result<()> {
        // Staging bundle (D12): the raw pinned tarball + the extracted tree/ +
        // (fetch.rs adds) the signed channel manifest + minisig. The root
        // helper re-verifies everything from these bytes alone.
        crate::util::fs::atomic_write(&tmp.join("payload.tar.gz"), tarball, 0o644)?;
        let tree = tmp.join("tree");
        std::fs::create_dir(&tree)?;
        safe_unpack(tarball, &tree)?;
        verify_tree(&tree)?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }

    let dest = staging_root.join(version.to_string());
    crate::util::fs::replace_dir(&tmp, &dest)?; // also a re-stage of the same version
    Ok(dest)
}

/// Whether `state/update-request.json` already asks for `version` with this
/// manifest's sha256, and its staging bundle is in place: the run that held the
/// staging lock while this one waited staged it (Layer 7 §9.2, S1: a concurrent
/// run stages once). The file is the daemon's own; an unreadable or oversized
/// one answers `false` (stage again).
pub fn already_requested(state_dir: &Path, version: &Calver, manifest_sha256: &str) -> bool {
    const REQUEST_MAX_BYTES: u64 = 64 * 1024;
    let path = state_dir.join("update-request.json");
    let Ok(meta) = std::fs::metadata(&path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > REQUEST_MAX_BYTES {
        return false;
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return false;
    };
    let Ok(req) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    let staged = state_dir.join("staging").join(version.to_string());
    req["version"].as_str() == Some(version.to_string().as_str())
        && req["manifest_sha256"].as_str() == Some(manifest_sha256)
        && staged.join("payload.tar.gz").is_file()
        && staged.join("channel-111-stable.toml.minisig").is_file()
}

/// Drop the daemon→helper signal (`state/update-request.json`, schema 1).
/// The 111node-update.path unit watches this file.
pub fn write_update_request(
    state_dir: &Path,
    version: &Calver,
    manifest_sha256: &str,
    staged_path: &Path,
) -> anyhow::Result<()> {
    let body = serde_json::json!({
        "schema": 1,
        "version": version.to_string(),
        "manifest_sha256": manifest_sha256,
        "staged_path": staged_path.to_string_lossy(),
        "requested_at": time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| "unknown".into()),
    });
    crate::util::fs::atomic_write(
        &state_dir.join("update-request.json"),
        body.to_string().as_bytes(),
        0o644,
    )
}

#[cfg(test)]
mod tests {
    // Fetch/stage coverage in tests/updater_stage.rs; the bound's and the lock's own rules here.
    use super::*;

    const GIB: u64 = 1 << 30;

    fn release() -> Calver {
        "2026.12.01".parse().unwrap()
    }

    /// `[stores]` of a release that migrates the stores it is given.
    fn newer(fabric: bool, node_state: bool) -> StoreVersions {
        let next = |yes: bool, ours: i64| yes.then(|| u32::try_from(ours).unwrap() + 1);
        StoreVersions {
            fabric: next(fabric, mesh_store::schema::SCHEMA_VERSION),
            node_state: next(node_state, state::schema::SCHEMA_VERSION),
        }
    }

    /// A sparse file of `len` bytes: a store of any size that takes no room.
    fn sparse(root: &Path, rel: &str, len: u64) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        File::create(p).unwrap().set_len(len).unwrap();
    }

    fn judge(root: &Path, writes: StoreVersions, secs_per_gib: u64) -> Result<(), NoCopy> {
        CopyBound::new(secs_per_gib).judge(root, release(), writes)
    }

    fn refused(r: Result<(), NoCopy>) -> Vec<StorageStore> {
        r.unwrap_err().stores.iter().map(|s| s.store).collect()
    }

    /// What a copy may take on this disk now: the free bytes above the floor.
    fn room(root: &Path) -> (u64, u64) {
        let disk = disk_space(root).unwrap();
        (disk.free.saturating_sub(disk.floor()), disk.floor())
    }

    #[test]
    fn the_time_of_a_copy_is_rounded_up_and_never_wraps() {
        for (bytes, rate, secs) in [
            (0, 160, 0),
            (1, 160, 1),
            (GIB, 160, 160),
            (GIB + 1, 160, 161),
            (15 * GIB / 4, 160, 600),
            (u64::MAX, 1, 1 << 34),
            (u64::MAX, u64::MAX, u64::MAX),
        ] {
            assert_eq!(copy_secs(bytes, rate), secs, "{bytes} at {rate}");
        }
    }

    #[test]
    fn a_copy_that_takes_the_whole_probation_is_refused() {
        let t = tempfile::tempdir().unwrap();
        sparse(t.path(), "fabric/store.db", 1 << 20);
        let per_mib = |secs: u64| secs * 1024;
        judge(t.path(), newer(true, false), per_mib(PROBATION_SECS - 1)).unwrap();
        for rate in [per_mib(PROBATION_SECS), u64::MAX] {
            let no = judge(t.path(), newer(true, false), rate).unwrap_err();
            assert_eq!(no.stores[0].needed_bytes, (1 << 20) + room(t.path()).1);
            assert!(no.stores[0].too_slow, "there is room");
            assert!(no.reason.contains("fabric/store.db"), "{}", no.reason);
        }
    }

    #[test]
    fn a_store_that_does_not_migrate_or_does_not_exist_asks_for_nothing() {
        let t = tempfile::tempdir().unwrap();
        // No store yet, nor one with a page in it: the release makes its own.
        judge(t.path(), newer(true, true), u64::MAX).unwrap();
        sparse(t.path(), "fabric/store.db", 0);
        judge(t.path(), newer(true, true), u64::MAX).unwrap();
        // No table, the versions this build writes, and older ones, over stores no disk holds.
        for store in ["fabric/store.db", "node/state.db"] {
            sparse(t.path(), store, 1 << 43);
        }
        let ours = newer(true, true);
        let less = |v: Option<u32>, n: u32| v.map(|v| v.saturating_sub(n));
        for writes in [0, 1, 2].map(|n| StoreVersions {
            fabric: less(ours.fabric, n).filter(|_| n > 0),
            node_state: less(ours.node_state, n).filter(|_| n > 0),
        }) {
            judge(t.path(), writes, u64::MAX).unwrap();
        }
        // The one of the two that migrates is the one asked about.
        assert_eq!(
            refused(judge(t.path(), newer(false, true), 0)),
            [StorageStore::NodeState]
        );
        assert_eq!(
            refused(judge(t.path(), newer(true, true), 0)),
            [StorageStore::Fabric, StorageStore::NodeState]
        );
    }

    #[test]
    fn the_copies_stand_beside_each_other_and_hold_what_the_wal_does() {
        let t = tempfile::tempdir().unwrap();
        let (room, floor) = room(t.path());
        let part = room / 5 * 3;
        sparse(t.path(), "fabric/store.db", part);
        sparse(t.path(), "node/state.db", part);
        judge(t.path(), newer(true, false), 0).unwrap();
        judge(t.path(), newer(false, true), 0).unwrap();
        let no = judge(t.path(), newer(true, true), 0).unwrap_err();
        let want = RefusedSpace {
            release: release(),
            store: StorageStore::NodeState,
            needed_bytes: 2 * part + floor,
            too_slow: false,
        };
        assert_eq!(no.stores, [want]);
        // One time for both, too: two of three fifths of the probation.
        sparse(t.path(), "fabric/store.db", GIB / 1024);
        sparse(t.path(), "node/state.db", GIB / 1024);
        let rate = PROBATION_SECS / 5 * 3 * 1024;
        judge(t.path(), newer(true, false), rate).unwrap();
        assert_eq!(
            refused(judge(t.path(), newer(true, true), rate)),
            [StorageStore::NodeState]
        );
        // What the `-wal` holds is folded into the file before the copy.
        judge(t.path(), newer(true, false), 0).unwrap();
        sparse(t.path(), "fabric/store.db-wal", 2 * room);
        assert_eq!(
            refused(judge(t.path(), newer(true, false), 0)),
            [StorageStore::Fabric]
        );
    }

    #[test]
    fn a_store_that_cannot_be_read_refuses_the_update_and_no_consent_is_offered() {
        let t = tempfile::tempdir().unwrap();
        let db = t.path().join("fabric/store.db");
        std::fs::create_dir_all(&db).unwrap();
        let no = judge(t.path(), newer(true, true), 0).unwrap_err();
        assert!(no.stores.is_empty(), "{no:?}");
        assert!(no.reason.contains("not a regular file"), "{}", no.reason);
        std::fs::remove_dir(&db).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", &db).unwrap();
        assert!(judge(t.path(), newer(true, false), 0).is_err());
        // A directory that is none.
        std::fs::remove_dir_all(t.path().join("fabric")).unwrap();
        std::fs::write(t.path().join("fabric"), b"").unwrap();
        let no = judge(t.path(), newer(true, false), 0).unwrap_err();
        assert!(no.stores.is_empty(), "{no:?}");
    }

    #[test]
    fn a_consent_lets_go_of_its_own_store_and_release_under_the_text_owed_now() {
        let t = tempfile::tempdir().unwrap();
        let state_dir = t.path().join("state");
        std::fs::create_dir(&state_dir).unwrap();
        for store in ["fabric/store.db", "node/state.db"] {
            sparse(t.path(), store, 1 << 43);
        }
        let both = newer(true, true);
        let accept = |release: &str, store, text: &str| {
            let hash = consent::hash(text);
            let release = release.to_string();
            let c = UpdateWithoutCopy {
                release,
                store,
                hash,
            };
            settings::update(&state_dir, |s| s.record_update_without_copy(&c)).unwrap();
        };
        let (fabric, node_state) = (StorageStore::Fabric, StorageStore::NodeState);
        let text = |r: &str, s| without_copy_text(r, s);
        accept("2026.12.02", fabric, &text("2026.12.02", fabric));
        accept("2026.12.01", fabric, &text("2026.12.01", node_state));
        assert_eq!(refused(judge(t.path(), both, 0)), [fabric, node_state]);
        accept("2026.12.01", fabric, &text("2026.12.01", fabric));
        assert_eq!(refused(judge(t.path(), both, 0)), [node_state]);
        accept("2026.12.01", node_state, &text("2026.12.01", node_state));
        // One read for a check: what it found holds for each origin it asks.
        let bound = CopyBound::new(u64::MAX);
        bound.judge(t.path(), release(), both).unwrap();
        std::fs::remove_file(settings::path(&state_dir)).unwrap();
        bound.judge(t.path(), release(), both).unwrap();
        assert_eq!(refused(judge(t.path(), both, 0)), [fabric, node_state]);
        // Settings that cannot be used are no consent.
        std::fs::write(settings::path(&state_dir), b"[]").unwrap();
        assert_eq!(refused(judge(t.path(), both, 0)), [fabric, node_state]);
    }

    /// §15.2, verbatim.
    #[test]
    fn the_consent_says_what_the_spec_says() {
        assert_eq!(
            without_copy_text("2026.12.01", StorageStore::Fabric),
            "Install 2026.12.01 without a rollback copy of messages. This node cannot keep a copy \
             while it updates: there is not enough free space, or the copy would not finish in time. \
             If this release fails, messages stay closed until the next update."
        );
        assert_eq!(
            without_copy_text("2026.12.01", StorageStore::NodeState),
            "Install 2026.12.01 without a rollback copy of the agent's history and repair records. \
             This node cannot keep a copy while it updates: there is not enough free space, or the \
             copy would not finish in time. If this release fails, the agent's history and repair \
             records stay closed until the next update."
        );
    }

    #[test]
    fn a_held_lock_is_held_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let first = match StagingLock::acquire(dir.path(), LockWait::NoWait).unwrap() {
            LockTake::Taken(l) => l,
            LockTake::Held => panic!("a fresh lock is free"),
        };
        assert!(!first.waited());
        assert!(StagingLock::path(dir.path()).is_file());
        // flock is per open file description: a second open conflicts even in
        // the same process (the daemon's loop against a --from run).
        assert!(matches!(
            StagingLock::acquire(dir.path(), LockWait::NoWait).unwrap(),
            LockTake::Held
        ));
        drop(first);
        // A child another test forks shares the descriptor until its exec closes
        // it (O_CLOEXEC): the release can take that instant to show.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match StagingLock::acquire(dir.path(), LockWait::NoWait).unwrap() {
                LockTake::Taken(_) => break,
                LockTake::Held if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                LockTake::Held => panic!("the lock stayed held after its release"),
            }
        }
    }

    #[test]
    fn a_waiting_take_blocks_until_release() {
        let dir = tempfile::tempdir().unwrap();
        let LockTake::Taken(held) = StagingLock::acquire(dir.path(), LockWait::Wait).unwrap()
        else {
            panic!("a fresh lock is free");
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let path = dir.path().to_path_buf();
        let waiter = std::thread::spawn(move || {
            let take = StagingLock::acquire(&path, LockWait::Wait).unwrap();
            let LockTake::Taken(ref l) = take else {
                panic!("a waiting take never answers Held");
            };
            assert!(l.waited());
            tx.send(()).unwrap();
            drop(take);
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the waiter must block while the lock is held"
        );
        drop(held);
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("the waiter takes the lock once it is released");
        waiter.join().unwrap();
    }

    #[test]
    fn the_lock_file_is_cloexec_and_never_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let LockTake::Taken(l) = StagingLock::acquire(dir.path(), LockWait::NoWait).unwrap() else {
            panic!("a fresh lock is free");
        };
        // SAFETY: F_GETFD on a descriptor `l` owns.
        let flags = unsafe { libc::fcntl(l._file.as_raw_fd(), libc::F_GETFD) };
        assert!(flags & libc::FD_CLOEXEC != 0, "O_CLOEXEC");
        drop(l);

        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("elsewhere");
        std::fs::write(&target, b"").unwrap();
        let planted = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&target, StagingLock::path(planted.path())).unwrap();
        let err = StagingLock::acquire(planted.path(), LockWait::NoWait).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP), "{err}");
    }
}
