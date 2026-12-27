//! Layer 8 (`os/8-storage/README.md` §13.6 (1), (2); §15.1 `update_without_copy`; §2.5): the
//! daemon's side of a store migration, from the consent that lets one go without its copy to the
//! end of the rollback window (row D17).
//!
//! **Before** ([`at_start`]; [`copy_for`]). The running release and its accepted
//! `update_without_copy` entries are read once at the start, before a store opens. A store with
//! such an entry migrates uncopied; every other one is copied first, also when the settings cannot
//! be read. The hash was compared by the updater that installed this release (§13.6 (5)).
//!
//! **After** ([`on_pass`], §4.3 step 7). Once the probation journal (`state/update.json`) shows the
//! running release confirmed nothing goes back to the last one, and what a revert would have needed
//! is deleted: every `*.pre-v<N>` of the two stores (a cut one's files too), `agent/legacy-v0/` and
//! `state/heal/legacy-v0.jsonl`; this release's entries are forgotten. The first pass after a start
//! looks for them. With nothing there the journal is never read; while something waits a pass costs
//! one `stat` of the journal, which is read when it changed. No journal, or one of another release,
//! deletes nothing. A copy goes only while its own store is in use, and the legacy files only while
//! the store that took them in is: they may be the last whole ones. A deletion that fails is said
//! once and tried again at the next start.
//!
//! **Reverted.** The first start under another release forgets the entries of the one the journal
//! shows reverted ([`at_start`]): accepted once, for one try.
//!
//! **Failed** (a full disk, an I/O error). Only a start copies and migrates a store (§13.6 (1)): one
//! that could not be is whole and stays closed for the run, and the next start tries again.
//!
//! **Killed, step by step.** N is the new release, N-1 the one a revert starts, the guard
//! `111 update-guard` at the revert (§13.6 (3); row L4). Each store goes through this on its own.
//!
//! | killed | the store | N's next start | N-1, after a revert |
//! |---|---|---|---|
//! | before or in the copy | whole at the old version | drops the `.tmp`, copies again | opens it (the guard deletes the `.tmp`) |
//! | copy finished, no step migrated | the same | keeps the copy, migrates | opens it, or the same bytes the guard put back |
//! | between two steps | a version between | keeps the copy, goes on | opens the copy the guard put back |
//! | migrated, not confirmed | N's version | opens it | opens the copy the guard put back |
//! | in the legacy import (`state/legacy.rs`) | N's version, some files taken in and moved | takes in the rest, the cut one again | keeps no such store: the guard moves the files back |
//! | confirmed, some files deleted | N's version | deletes the rest | is not reverted to |
//!
//! So a store is at every moment one that N migrates or opens, and beside it stands, from before
//! its first step until N is confirmed, the one N-1 opens. Two starts find neither, and the store
//! then stays closed, whole, until the next update: a revert under an accepted
//! `update_without_copy`, as its text says, and N-1 put back after the confirmation because N's own
//! files are damaged (`update_guard`'s hash check). One thing rests on the guard: it puts a finished
//! copy back at every revert, also over a store that never migrated. Left standing, the copy would
//! be kept for N's next try, older than what N-1 wrote since.

use crate::daemon::housekeeping::PassCtx;
use crate::daemon::state::legacy::{LEGACY_DIR, RING_LEGACY};
use crate::daemon::state::{self, NodeState};
use crate::daemon::storage::settings::{self, StorageStore};
use crate::daemon::DaemonLayout;
use crate::probation::Journal;
use crate::update_helper::current_version;
use crate::util::fs::fsync_dir;
use mesh111::store::MigrationCopy;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Error, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The probation journal, under `state/`.
const JOURNAL: &str = "update.json";
/// In `agent/legacy-v0/`: deleted first, so that no kill leaves a proposal without its decision.
const PROPOSALS: &str = "proposals";

/// What this run knows of one root's migrations.
#[derive(Debug, Default)]
struct Run {
    /// The running release (`current` at the start: an update moves it before the restart).
    release: Option<String>,
    /// The stores this release may migrate without a copy.
    without_copy: Vec<StorageStore>,
    /// No pass of this run has looked yet. One look is enough: what waits is made by a start alone.
    look: bool,
    waiting: Leftovers,
    /// The journal as last read: which file it was, and whether it shows this release confirmed.
    journal: Option<(Stamp, bool)>,
}

/// What waits for the release to be confirmed.
#[derive(Debug, Default, PartialEq, Eq)]
struct Leftovers {
    fabric: Vec<PathBuf>,
    node_state: Vec<PathBuf>,
    /// `agent/legacy-v0/` and `state/heal/legacy-v0.jsonl`, those that stand.
    legacy: Vec<PathBuf>,
    /// This release's `update_without_copy` entries.
    consents: bool,
}

impl Leftovers {
    fn none(&self) -> bool {
        *self == Leftovers::default()
    }
}

/// The runs of this process, by root (the daemon has one).
static RUNS: Mutex<BTreeMap<PathBuf, Run>> = Mutex::new(BTreeMap::new());

fn runs() -> MutexGuard<'static, BTreeMap<PathBuf, Run>> {
    RUNS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The daemon's start, before any store opens (module doc): the running release, its accepted
/// `update_without_copy` entries, and those of a reverted release forgotten.
pub fn at_start(layout: &DaemonLayout) {
    let release = current_version(layout);
    let state_dir = layout.state_dir();
    let entries = match settings::load(&state_dir) {
        Ok(loaded) => loaded.settings.update_without_copy(),
        Err(e) => {
            eprintln!("111 storage: {e}; every migration keeps its copy");
            Vec::new()
        }
    };
    let ours = |r: &str| release.as_deref() == Some(r);
    if entries.iter().any(|e| !ours(&e.release)) {
        let gone = journal_stamp(&state_dir)
            .and_then(|_| read_journal(&state_dir))
            .filter(|j| !j.pending && !j.health_confirmed && !ours(&j.version));
        if let Some(j) = gone {
            forget(&state_dir, &j.version);
        }
    }
    let run = Run {
        without_copy: entries
            .iter()
            .filter(|e| ours(&e.release))
            .map(|e| e.store)
            .collect(),
        release,
        look: true,
        ..Run::default()
    };
    runs().insert(layout.root.clone(), run);
}

/// Whether a migration of `store` keeps a copy first (§13.6 (1), (5)): always, but under an
/// accepted `update_without_copy` for this release and this store.
pub fn copy_for(root: &Path, store: StorageStore) -> MigrationCopy {
    match runs().get(root) {
        Some(run) if run.without_copy.contains(&store) => MigrationCopy::Skip,
        _ => MigrationCopy::Take,
    }
}

/// §4.3 step 7, before the node-state store's own: what a confirmed release no longer needs is
/// deleted (module doc).
pub fn on_pass(ctx: &PassCtx, store: &NodeState) {
    let root = store.root();
    let mut runs = runs();
    let Some(run) = runs.get_mut(root) else {
        return;
    };
    let Some(release) = run.release.clone() else {
        return; // no release runs from here: none is confirmed
    };
    if std::mem::take(&mut run.look) {
        run.waiting = state::blocking(|| look(root, !run.without_copy.is_empty()));
    }
    if run.waiting.none() {
        return;
    }
    let state_dir = root.join("state");
    if !confirmed(run, &state_dir, &release) {
        return;
    }
    let fabric_live = ctx.fabric_live_bytes.is_some();
    let node_state_opens = store.unavailable().is_none();
    let node_state_stands = node_state_opens && store.path().is_file();
    let mut go = Vec::new();
    if fabric_live {
        go.append(&mut run.waiting.fabric);
    }
    if node_state_stands {
        go.append(&mut run.waiting.node_state);
        go.append(&mut run.waiting.legacy);
    }
    let needed = |s: &StorageStore| match s {
        StorageStore::Fabric => !fabric_live,
        StorageStore::NodeState => !node_state_opens,
    };
    let forgets = run.waiting.consents && !run.without_copy.iter().any(needed);
    if forgets {
        run.waiting.consents = false;
        run.without_copy.clear();
    }
    drop(runs);
    state::blocking(|| {
        let deleted = go.iter().filter(|p| delete(root, p)).count();
        if deleted > 0 {
            eprintln!(
                "111 storage: release {release} is confirmed: {deleted} file(s) kept for a revert \
                 deleted"
            );
        }
        if forgets {
            forget(&state_dir, &release);
        }
    });
}

/// Whether the journal shows `release` confirmed: one `stat`, and a read when it changed.
fn confirmed(run: &mut Run, state_dir: &Path, release: &str) -> bool {
    let Some(stamp) = journal_stamp(state_dir) else {
        run.journal = None;
        return false;
    };
    match run.journal {
        Some((read, shown)) if read == stamp => shown,
        _ => {
            let shown = read_journal(state_dir)
                .is_some_and(|j| j.health_confirmed && !j.pending && j.version == release);
            run.journal = Some((stamp, shown));
            shown
        }
    }
}

/// Which file the journal is (it is replaced whole): device, inode, length, mtime.
type Stamp = (u64, u64, u64, i64, i64);

/// The journal's stamp; `None` when there is none, or something no updater of ours wrote.
fn journal_stamp(state_dir: &Path) -> Option<Stamp> {
    let m = fs::symlink_metadata(state_dir.join(JOURNAL)).ok()?;
    m.is_file()
        .then(|| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
}

fn read_journal(state_dir: &Path) -> Option<Journal> {
    Journal::read(&state_dir.join(JOURNAL)).unwrap_or_else(|e| {
        eprintln!("111 storage: {e:#}; what is kept for a revert stays");
        None
    })
}

/// What waits under `root` now.
fn look(root: &Path, consents: bool) -> Leftovers {
    let node = root.join(state::DIR);
    let stands = |rel: &str| {
        let p = root.join(rel);
        fs::symlink_metadata(&p).is_ok().then_some(p)
    };
    Leftovers {
        fabric: copies(&root.join("fabric"), mesh111::store::DB_FILE),
        node_state: copies(&node, state::DB_FILE),
        legacy: [LEGACY_DIR, RING_LEGACY]
            .into_iter()
            .filter_map(stands)
            .collect(),
        consents,
    }
}

/// The files in `dir` a migration of `db` kept or left: `<db>.pre-v<N>`, a cut one's `.tmp`, and
/// the `-wal` and `-shm` of either.
fn copies(dir: &Path, db: &str) -> Vec<PathBuf> {
    let ours = |name: &str| {
        let version = name.strip_prefix(db)?.strip_prefix(".pre-v")?;
        let rest = version.trim_start_matches(|c: char| c.is_ascii_digit());
        let kept = matches!(
            rest,
            "" | "-wal" | "-shm" | ".tmp" | ".tmp-wal" | ".tmp-shm"
        );
        (rest.len() < version.len() && kept).then_some(())
    };
    let is_dir = fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir());
    let Some(read) = is_dir.then(|| fs::read_dir(dir).ok()).flatten() else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().and_then(ours).is_some())
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// One leftover deleted, made to last, and whether it was: a file or a link unlinked, never what a
/// link names; a failure said.
fn delete(root: &Path, p: &Path) -> bool {
    let gone = match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => delete_legacy(p),
        Ok(_) => fs::remove_file(p),
        Err(e) => Err(e),
    };
    let lasts =
        |()| fsync_dir(p.parent().unwrap_or(root)).map_err(|e| Error::other(format!("{e:#}")));
    match gone.and_then(lasts) {
        Ok(()) => true,
        Err(e) => {
            if e.kind() != ErrorKind::NotFound {
                let name = p.strip_prefix(root).unwrap_or(p).display();
                eprintln!("111 storage: {name}: {e}; tried again at the next start");
            }
            false
        }
    }
}

/// `agent/legacy-v0/` ([`PROPOSALS`] first). `remove_dir_all` follows no link.
fn delete_legacy(dir: &Path) -> std::io::Result<()> {
    let proposals = dir.join(PROPOSALS);
    if fs::symlink_metadata(&proposals).is_ok_and(|m| m.is_dir()) {
        fs::remove_dir_all(&proposals)?;
        fsync_dir(dir).map_err(|e| Error::other(format!("{e:#}")))?;
    }
    fs::remove_dir_all(dir)
}

/// This release's or a reverted one's `update_without_copy` entries gone (§15.1).
fn forget(state_dir: &Path, release: &str) {
    if let Err(e) = settings::update(state_dir, |s| s.forget_update_without_copy(release)) {
        eprintln!("111 storage: the update_without_copy entries of {release} stay: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::{Durability, StateError};
    use crate::daemon::storage::settings::UpdateWithoutCopy;
    use mesh111::keys::ModeS;
    use zeroize::Zeroizing;

    const OLD: &str = "2026.11.1";
    const NEW: &str = "2026.12.1";

    /// A root whose `current` is [`NEW`], and its node-state store, written once and closed.
    struct Node {
        t: tempfile::TempDir,
        store: NodeState,
    }

    /// A pass with the fabric live.
    const LIVE: PassCtx = PassCtx {
        disk: None,
        disk_low: false,
        fabric_live_bytes: Some(0),
        tick: 0,
    };

    /// What the migrations of a start leave, beside names that are none of theirs.
    const COPIES: [&str; 6] = [
        "fabric/store.db.pre-v5",
        "fabric/store.db.pre-v5-wal",
        "fabric/store.db.pre-v6.tmp",
        "fabric/store.db.pre-v6.tmp-shm",
        "node/state.db.pre-v2",
        "node/state.db.pre-v12.tmp-wal",
    ];
    const LEGACY: [&str; 4] = [
        "agent/legacy-v0/conversations/c-1.jsonl",
        "agent/legacy-v0/proposals/p-1.json",
        "agent/legacy-v0/decisions/p-1.json",
        RING_LEGACY,
    ];
    const OTHERS: [&str; 7] = [
        "fabric/store.db",
        "fabric/store.db.pre-v",
        "fabric/store.db.pre-v5.keep",
        "fabric/state.db.pre-v5",
        "node/state.db.pre-vx",
        "agent/work/t-1/out.txt",
        "state/heal/ring.jsonl",
    ];

    impl Node {
        fn new() -> Node {
            let t = tempfile::tempdir().unwrap();
            let keys = ModeS::new(Zeroizing::new([7; 32]), [8; 32]);
            let store = NodeState::new(t.path(), &keys);
            store
                .write(Durability::Full, |w| -> Result<(), StateError> {
                    w.next_seq().map(|_| ())
                })
                .unwrap();
            store.on_pass();
            store.on_pass();
            assert!(!store.is_open());
            fs::create_dir_all(t.path().join("state")).unwrap();
            let node = Node { t, store };
            node.runs(NEW);
            node
        }

        fn root(&self) -> &Path {
            self.t.path()
        }

        fn layout(&self) -> DaemonLayout {
            DaemonLayout {
                root: self.root().to_path_buf(),
                etc: self.root().join("etc"),
            }
        }

        fn state(&self) -> PathBuf {
            self.root().join("state")
        }

        /// `current` names `release`.
        fn runs(&self, release: &str) {
            let link = self.root().join("current");
            let _ = fs::remove_file(&link);
            std::os::unix::fs::symlink(self.root().join("releases").join(release), link).unwrap();
        }

        fn put(&self, files: &[&str]) {
            for f in files {
                let p = self.root().join(f);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, b"x").unwrap();
            }
        }

        fn standing(&self, files: &[&'static str]) -> Vec<&'static str> {
            let stands = |f: &&&str| self.root().join(f).exists();
            files.iter().filter(stands).copied().collect()
        }

        fn journal(&self, version: &str, pending: bool, health_confirmed: bool) {
            Journal {
                schema: 1,
                pending,
                version: version.into(),
                previous: OLD.into(),
                deadline_epoch: 0,
                health_confirmed,
                ..Default::default()
            }
            .write(&self.state().join(JOURNAL))
            .unwrap();
        }

        fn accept(&self, release: &str, store: StorageStore) {
            let consent = UpdateWithoutCopy {
                release: release.into(),
                store,
                hash: "a".repeat(64),
            };
            settings::update(&self.state(), |s| s.record_update_without_copy(&consent)).unwrap();
        }

        /// The releases of the entries kept.
        fn accepted(&self) -> Vec<String> {
            let s = settings::load(&self.state()).unwrap().settings;
            let mut out: Vec<String> = s
                .update_without_copy()
                .into_iter()
                .map(|e| e.release)
                .collect();
            out.dedup();
            out
        }

        /// The journal this run read, if it read one.
        fn read(&self) -> Option<(Stamp, bool)> {
            runs().get(self.root()).unwrap().journal
        }
    }

    impl Drop for Node {
        fn drop(&mut self) {
            runs().remove(self.root());
        }
    }

    #[test]
    fn a_confirmed_release_deletes_the_copies_and_the_legacy_files_and_forgets_its_entries() {
        let n = Node::new();
        n.put(&COPIES);
        n.put(&LEGACY);
        n.put(&OTHERS);
        let outside = n.root().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("kept"), b"x").unwrap();
        std::os::unix::fs::symlink(&outside, n.root().join("agent/legacy-v0/tasks")).unwrap();
        std::os::unix::fs::symlink(outside.join("kept"), n.root().join("node/state.db.pre-v3"))
            .unwrap();
        n.accept(NEW, StorageStore::Fabric);
        n.accept(NEW, StorageStore::NodeState);
        n.accept("2027.1.1", StorageStore::Fabric);
        n.journal(NEW, false, true);
        at_start(&n.layout());
        on_pass(&LIVE, &n.store);
        assert_eq!(n.standing(&COPIES), [""; 0]);
        assert_eq!(n.standing(&LEGACY), [""; 0]);
        assert!(!n.root().join(LEGACY_DIR).exists());
        assert!(fs::symlink_metadata(n.root().join("node/state.db.pre-v3")).is_err());
        assert_eq!(n.standing(&OTHERS), OTHERS);
        assert!(outside.join("kept").exists(), "no link is followed");
        assert!(state::db_path(n.root()).exists());
        assert_eq!(n.accepted(), ["2027.1.1"]);
        assert_eq!(
            copy_for(n.root(), StorageStore::Fabric),
            MigrationCopy::Take
        );
    }

    /// In probation, of another release, reverted, absent or unreadable, the journal confirms
    /// nothing; once it does, the next pass sees it.
    #[test]
    fn nothing_is_deleted_until_the_journal_shows_this_release_confirmed() {
        let n = Node::new();
        n.put(&COPIES);
        n.put(&LEGACY);
        n.accept(NEW, StorageStore::NodeState);
        at_start(&n.layout());
        let kept = |why: &str| {
            on_pass(&LIVE, &n.store);
            assert_eq!(n.standing(&COPIES), COPIES, "{why}");
            assert_eq!(n.standing(&LEGACY), LEGACY, "{why}");
            assert_eq!(n.accepted(), [NEW], "{why}");
        };
        kept("no journal");
        n.journal(NEW, true, false);
        kept("in probation");
        n.journal(NEW, true, true);
        kept("not finalized");
        n.journal(NEW, false, false);
        kept("not confirmed");
        n.journal(OLD, false, true);
        kept("another release");
        fs::write(n.state().join(JOURNAL), b"{").unwrap();
        kept("not a journal");
        n.journal(NEW, false, true);
        let mut padded = fs::read(n.state().join(JOURNAL)).unwrap();
        padded.resize(1 << 20, b' ');
        fs::write(n.state().join(JOURNAL), padded).unwrap();
        kept("too large");
        n.journal(NEW, false, true);
        fs::rename(n.state().join(JOURNAL), n.state().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(n.state().join("elsewhere"), n.state().join(JOURNAL)).unwrap();
        kept("a link");
        fs::remove_file(n.state().join(JOURNAL)).unwrap();
        n.journal(NEW, false, true);
        on_pass(&LIVE, &n.store);
        assert_eq!(n.standing(&COPIES), [""; 0]);
        assert_eq!(n.standing(&LEGACY), [""; 0]);
        assert_eq!(n.accepted(), [""; 0]);
    }

    #[test]
    fn a_revert_forgets_the_reverted_releases_entries_at_the_next_start() {
        let n = Node::new();
        n.accept(NEW, StorageStore::Fabric);
        n.accept(NEW, StorageStore::NodeState);
        n.accept("2027.1.1", StorageStore::NodeState);
        // the release that failed, still in probation at its own start
        n.journal(NEW, true, false);
        at_start(&n.layout());
        assert_eq!(
            copy_for(n.root(), StorageStore::Fabric),
            MigrationCopy::Skip
        );
        // N-1 while nothing shows a revert: an update accepted and not installed yet keeps its entry
        n.runs(OLD);
        for (version, confirmed) in [(OLD, true), (NEW, true)] {
            n.journal(version, false, confirmed);
            at_start(&n.layout());
            assert_eq!(n.accepted(), [NEW, "2027.1.1"]);
        }
        // the guard reverted it
        n.journal(NEW, false, false);
        at_start(&n.layout());
        assert_eq!(n.accepted(), ["2027.1.1"]);
        for store in [StorageStore::Fabric, StorageStore::NodeState] {
            assert_eq!(copy_for(n.root(), store), MigrationCopy::Take);
        }
    }

    #[test]
    fn only_this_releases_entry_for_this_store_lets_it_migrate_uncopied() {
        let n = Node::new();
        n.accept(NEW, StorageStore::NodeState);
        n.accept(OLD, StorageStore::Fabric);
        let both =
            || [StorageStore::Fabric, StorageStore::NodeState].map(|s| copy_for(n.root(), s));
        assert_eq!(both(), [MigrationCopy::Take; 2], "before the start");
        at_start(&n.layout());
        assert_eq!(both(), [MigrationCopy::Take, MigrationCopy::Skip]);
        fs::write(settings::path(&n.state()), b"{").unwrap();
        at_start(&n.layout());
        assert_eq!(both(), [MigrationCopy::Take; 2], "unreadable settings");
        n.accept(NEW, StorageStore::NodeState);
        fs::remove_file(n.root().join("current")).unwrap();
        at_start(&n.layout());
        assert_eq!(both(), [MigrationCopy::Take; 2], "no release runs");
    }

    /// The Pi floor: a node with nothing to delete looks once a run and never reads the journal.
    #[test]
    fn a_node_with_nothing_to_delete_never_reads_the_journal() {
        let n = Node::new();
        n.journal(NEW, false, true);
        at_start(&n.layout());
        on_pass(&LIVE, &n.store);
        assert_eq!(n.read(), None);
        n.put(&COPIES);
        on_pass(&LIVE, &n.store);
        assert_eq!(n.read(), None, "looked for once");
        assert_eq!(n.standing(&COPIES), COPIES);
        at_start(&n.layout());
        on_pass(&LIVE, &n.store);
        assert!(n.read().is_some());
        assert_eq!(n.standing(&COPIES), [""; 0]);
    }

    /// A copy is the last whole one while its store does not open, and the legacy files while the
    /// store that took them in does not.
    #[test]
    fn what_a_store_that_is_not_in_use_may_need_stays() {
        let n = Node::new();
        n.put(&COPIES);
        n.put(&LEGACY);
        n.accept(NEW, StorageStore::Fabric);
        n.journal(NEW, false, true);
        at_start(&n.layout());
        let keyless = NodeState::without_key(n.root(), "no identity is loaded");
        let down = PassCtx {
            fabric_live_bytes: None,
            ..LIVE
        };
        on_pass(&down, &keyless);
        assert_eq!(n.standing(&COPIES), COPIES);
        assert_eq!(n.standing(&LEGACY), LEGACY);
        assert_eq!(n.accepted(), [NEW]);
        on_pass(&LIVE, &keyless);
        assert_eq!(n.standing(&COPIES), COPIES[4..]);
        assert_eq!(n.standing(&LEGACY), LEGACY);
        assert_eq!(n.accepted(), [""; 0]);
        fs::rename(state::db_path(n.root()), n.root().join("gone")).unwrap();
        on_pass(&LIVE, &n.store);
        assert_eq!(n.standing(&COPIES), COPIES[4..], "no store took them in");
        fs::rename(n.root().join("gone"), state::db_path(n.root())).unwrap();
        on_pass(&LIVE, &n.store);
        assert_eq!(n.standing(&COPIES), [""; 0]);
        assert_eq!(n.standing(&LEGACY), [""; 0]);
    }
}
