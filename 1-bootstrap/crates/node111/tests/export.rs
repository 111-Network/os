//! Layer 8 row L3 (`os/8-storage/README.md` §13.2, §13.1; G13 (9) but the unit's restart, which is
//! row V3's): `111 store export` and `111 store import` as a person runs them, the real binary on a
//! scratch root with a real identity and real SQLCipher stores. The cuts between an import's steps
//! are tested beside the code (`src/store_export/mod.rs`).

use mesh111::blobs::BlobHash;
use mesh111::keys::{KeyProvider, ModeS, NODE_STATE_KDF_TAG, STORE_KDF_TAG};
use mesh111::store::{open_encrypted, Class, EpochDecision, OpenParams, Store};
use node111::daemon::fabric::sealer;
use node111::daemon::state::service::Ops;
use node111::daemon::state::{db_path, Durability, NodeState};
use node111::daemon::storage::lock;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The live identity's `announce_last` at every open here.
const LAST: u64 = 7;
/// Set on the child process that dies with its stores open: the root it fills.
const FILL: &str = "NODE111_TEST_EXPORT_FILL";

/// A stopped node: its root, and a directory for its exports.
struct Node {
    root: tempfile::TempDir,
    out: tempfile::TempDir,
}

impl Node {
    fn new() -> Node {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("state")).unwrap();
        node111::identity::generate(&root.path().join("identity")).unwrap();
        Node {
            root,
            out: tempfile::tempdir().unwrap(),
        }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.out.path().join(name)
    }

    fn command(&self, verb: &str, flag: &str, file: &Path) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_111"));
        c.args(["store", verb, flag]).arg(file);
        c.env("NODE111_ROOT", self.root.path());
        c
    }

    fn export(&self, file: &Path) -> Output {
        self.command("export", "--out", file).output().unwrap()
    }

    fn import(&self, file: &Path) -> Output {
        self.command("import", "--from", file).output().unwrap()
    }

    /// An export of the node as it is.
    fn exported(&self, name: &str) -> PathBuf {
        let file = self.file(name);
        ok(self.export(&file));
        file
    }

    /// Every file under `fabric/` and `node/` with its bytes: what a refused verb leaves as it was.
    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut all = Vec::new();
        let mut dirs = vec![self.at("fabric"), self.at("node")];
        while let Some(dir) = dirs.pop() {
            for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
                match e.file_type().unwrap().is_dir() {
                    true => dirs.push(e.path()),
                    false => all.push((e.path(), fs::read(e.path()).unwrap())),
                }
            }
        }
        all.sort();
        all
    }
}

/// The verb's output, or its error.
fn ok(out: Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    String::from_utf8(out.stdout).unwrap()
}

/// The error of a verb that must refuse with status 1.
fn refused(out: Output) -> String {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    String::from_utf8(out.stderr).unwrap()
}

fn keys(root: &Path) -> ModeS {
    let id = node111::identity::load(&root.join("identity")).unwrap();
    sealer::node_state_keys(&id).unwrap()
}

fn open_fabric(root: &Path) -> (Store, EpochDecision) {
    let params = OpenParams {
        announce_last: LAST,
        restore_floor_set: false,
    };
    Store::open_with(&root.join("fabric"), &keys(root), &params).unwrap()
}

fn attachment(text: &str) -> Vec<u8> {
    text.as_bytes().repeat(20_000)
}

/// `text` in both stores as the daemon writes it: an attachment and a public object that can be
/// fetched again, the display times, a record of the node's state. The fabric store is still open.
fn fill(root: &Path, text: &str) -> (Store, BlobHash, BlobHash) {
    let (mut fabric, decision) = open_fabric(root);
    if matches!(decision, EpochDecision::Mint(_)) {
        fabric.record_epoch(LAST).unwrap();
    }
    let own = fabric
        .blob_put_private(&attachment(text), Class::Human)
        .unwrap();
    let public = fabric
        .blob_put_public(text.as_bytes(), Class::Kb, true)
        .unwrap();
    fs::write(root.join("fabric/display-times"), text.repeat(16)).unwrap();
    NodeState::new(root, &keys(root))
        .write(Durability::Full, |w| {
            Ops::new(w).put("agent/tasks", "t1", "done", text.as_bytes())
        })
        .unwrap();
    (fabric, own.0, public)
}

fn record(root: &Path) -> Option<String> {
    let conn = open_encrypted(
        &db_path(root),
        &keys(root).key_for(NODE_STATE_KDF_TAG).unwrap(),
    );
    let sql = "SELECT CAST(body AS TEXT) FROM records";
    conn.unwrap().query_row(sql, [], |r| r.get(0)).ok()
}

/// Not a test by itself: a daemon killed with its stores open.
#[test]
fn child() {
    let Ok(root) = std::env::var(FILL) else {
        return;
    };
    let root = Path::new(&root);
    let _fabric = fill(root, "before the kill");
    let conn = open_encrypted(
        &db_path(root),
        &keys(root).key_for(NODE_STATE_KDF_TAG).unwrap(),
    )
    .unwrap();
    conn.execute(
        "UPDATE records SET body = CAST('the last commit' AS BLOB)",
        [],
    )
    .unwrap();
    // SAFETY: SIGKILL to this very process.
    unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
    std::thread::park();
}

#[test]
fn both_verbs_refuse_while_the_node_holds_the_lock() {
    let node = Node::new();
    fill(node.root.path(), "here").0.close(LAST).unwrap();
    let file = node.exported("a.111");
    let before = node.files();
    let _daemon = lock::acquire(node.root.path()).unwrap();
    for out in [node.export(&node.file("b.111")), node.import(&file)] {
        let err = refused(out);
        assert!(
            err.contains("Stop the node first: sudo systemctl stop 111node"),
            "{err}"
        );
    }
    assert!(!node.file("b.111").exists());
    assert_eq!(node.files(), before);
}

/// The commits a crash left in the WALs and the attachments come back on a node that has only its
/// identity; the public object that can be fetched again does not, and its row says so.
#[test]
fn an_export_after_a_kill_holds_the_last_commits_and_the_attachments() {
    let node = Node::new();
    let root = node.root.path();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["child", "--exact"])
        .env(FILL, root)
        .status()
        .unwrap();
    assert!(!status.success());
    for wal in ["fabric/store.db-wal", "node/state.db-wal"] {
        assert!(fs::metadata(node.at(wal)).unwrap().len() > 0, "{wal}");
    }
    let file = node.exported("a.111");
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    fs::remove_dir_all(node.at("fabric")).unwrap();
    fs::remove_dir_all(node.at("node")).unwrap();
    ok(node.import(&file));
    assert_eq!(record(root).as_deref(), Some("the last commit"));
    let times = fs::read_to_string(node.at("fabric/display-times")).unwrap();
    assert_eq!(times, "before the kill".repeat(16));
    let (fabric, _) = open_fabric(root);
    let own = attachment("before the kill");
    let hashes: Vec<_> = fs::read_dir(node.at("fabric/blobs"))
        .unwrap()
        .map(|e| BlobHash::from_hex(e.unwrap().file_name().to_str().unwrap()).unwrap())
        .collect();
    assert_eq!(hashes.len(), 1, "{hashes:?}");
    assert_eq!(
        *fabric.blob_read_private(&hashes[0], u64::MAX).unwrap(),
        own
    );
    let public = fabric
        .blob(&BlobHash::of(b"before the kill"))
        .unwrap()
        .unwrap();
    assert!(!public.present && public.refetchable);
}

/// The round trip through the binary: both stores come back and pass `quick_check`, what they
/// replaced is kept, and the imported fabric store mints a new epoch at its first open though the
/// one exported was closed cleanly. The export itself changes no epoch.
#[test]
fn a_round_trip_restores_both_stores_and_the_first_open_mints() {
    let node = Node::new();
    let root = node.root.path();
    let (fabric, own, public) = fill(root, "exported");
    fabric.close(LAST).unwrap();
    let file = node.exported("a.111");
    let (fabric, decision) = open_fabric(root);
    assert_eq!(
        decision,
        EpochDecision::Keep { epoch: LAST },
        "the clean record is untouched"
    );
    fabric.close(LAST).unwrap();

    let (fabric, newer, _) = fill(root, "written since");
    fabric.close(LAST).unwrap();
    let said = ok(node.import(&file));
    for name in ["fabric/store.db", "node/state.db", "fabric/display-times"] {
        let kept = format!("{name}.replaced-1");
        assert!(said.contains(&kept) && node.at(&kept).is_file(), "{said}");
    }
    assert_eq!(record(root).as_deref(), Some("exported"));
    let keys = keys(root);
    for (db, tag) in [
        ("fabric/store.db", STORE_KDF_TAG),
        ("node/state.db", NODE_STATE_KDF_TAG),
    ] {
        for name in [db.to_string(), format!("{db}.replaced-1")] {
            let conn = open_encrypted(&node.at(&name), &keys.key_for(tag).unwrap()).unwrap();
            let verdict: String = conn
                .query_row("PRAGMA quick_check", [], |r| r.get(0))
                .unwrap();
            assert_eq!(verdict, "ok", "{name}");
            let mode = fs::metadata(node.at(&name)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
    }
    // The same import again, nothing run since: the stores in place are the export's.
    let before = node.files();
    let said = ok(node.import(&file));
    assert!(!said.contains("kept what was there"), "{said}");
    assert_eq!(node.files(), before);

    let (mut fabric, decision) = open_fabric(root);
    let EpochDecision::Mint(why) = decision else {
        panic!("{decision:?}");
    };
    assert!(why.unclean && !why.announce_mismatch, "{why:?}");
    assert!(fabric.blob(&own).unwrap().unwrap().present);
    // On this disk already: nothing to fetch.
    assert!(fabric.blob(&public).unwrap().unwrap().present);
    // Written since: not in the store, its file kept for the store set aside.
    assert!(fabric.blob(&newer).unwrap().is_none());
    assert!(node.at(&format!("fabric/blobs/{newer}/data")).is_file());
    fabric.record_epoch(LAST + 1).unwrap();
    drop(fabric);

    // The node ran: that store is kept too, and only that one.
    let said = ok(node.import(&file));
    assert!(said.contains("fabric/store.db.replaced-2"), "{said}");
    assert!(!said.contains("node/state.db.replaced"), "{said}");
    assert!(!node.at("node/state.db.replaced-2").exists());
}

/// A verb that did its work answers 0 though what it prints goes nowhere (a closed terminal, a pipe
/// that ended).
#[test]
fn a_verb_whose_output_is_lost_is_still_done() {
    let node = Node::new();
    fill(node.root.path(), "here").0.close(LAST).unwrap();
    let file = node.file("a.111");
    for mut verb in [
        node.command("export", "--out", &file),
        node.command("import", "--from", &file),
    ] {
        let full = fs::OpenOptions::new().write(true).open("/dev/full");
        let status = verb.stdout(full.unwrap()).status().unwrap();
        assert_eq!(status.code(), Some(0), "{verb:?}");
    }
    assert!(node.at("fabric/store.db.replaced-1").is_file());
}

/// One flipped byte anywhere, a cut file, another node's export, something else entirely: refused
/// at the signature, before a byte is decrypted or written.
#[test]
fn a_wrong_file_is_refused_before_it_is_opened() {
    let node = Node::new();
    fill(node.root.path(), "here").0.close(LAST).unwrap();
    let good = fs::read(node.exported("a.111")).unwrap();
    let before = node.files();
    let bad = node.file("bad.111");
    for (at, why) in [
        (0, "format"),
        (20, "changed or cut"),
        (good.len() / 2, "changed or cut"),
        (good.len() - 1, "changed or cut"),
    ] {
        let mut bytes = good.clone();
        bytes[at] ^= 1;
        fs::write(&bad, bytes).unwrap();
        let err = refused(node.import(&bad));
        assert!(
            err.contains(why) && err.contains("nothing was imported"),
            "{at}: {err}"
        );
    }
    fs::write(&bad, &good[..good.len() - 65_552]).unwrap();
    assert!(refused(node.import(&bad)).contains("changed or cut"));
    fs::write(&bad, b"hello").unwrap();
    assert!(refused(node.import(&bad)).contains("not a whole export"));
    assert!(refused(node.import(node.out.path())).contains("is not a file"));

    for args in [
        &["store"][..],
        &["store", "import"],
        &["store", "export", "--from", "x"],
    ] {
        let mut verb = Command::new(env!("CARGO_BIN_EXE_111"));
        verb.args(args).env("NODE111_ROOT", node.root.path());
        assert_eq!(verb.status().unwrap().code(), Some(2), "{args:?}");
    }

    let other = Node::new();
    fill(other.root.path(), "theirs").0.close(LAST).unwrap();
    let err = refused(node.import(&other.exported("b.111")));
    assert!(err.contains("another node wrote it"), "{err}");
    assert_eq!(node.files(), before);
}

/// Each store's version is checked against what this build writes; an older release never opens a
/// newer store.
#[test]
fn a_store_newer_than_this_build_is_refused() {
    for (db, tag) in [
        ("fabric/store.db", STORE_KDF_TAG),
        ("node/state.db", NODE_STATE_KDF_TAG),
    ] {
        let node = Node::new();
        let root = node.root.path();
        fill(root, "here").0.close(LAST).unwrap();
        let version = |v: i64| {
            let conn = open_encrypted(&node.at(db), &keys(root).key_for(tag).unwrap()).unwrap();
            let was: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            conn.pragma_update(None, "user_version", v).unwrap();
            was
        };
        let was = version(99);
        let file = node.exported("newer.111");
        version(was);
        let before = node.files();
        let err = refused(node.import(&file));
        assert!(
            err.contains(db) && err.contains("update this node first"),
            "{err}"
        );
        assert!(err.contains("nothing was replaced"), "{err}");
        assert_eq!(node.files(), before);
    }
}

/// `quick_check` runs on what the export holds before it takes a store's place.
#[test]
fn a_damaged_store_in_an_export_is_refused() {
    let node = Node::new();
    let root = node.root.path();
    fill(root, "here").0.close(LAST).unwrap();
    let conn = open_encrypted(
        &db_path(root),
        &keys(root).key_for(NODE_STATE_KDF_TAG).unwrap(),
    )
    .unwrap();
    // Two tables on one page: it decrypts and opens, and is not a store.
    conn.execute_batch(
        "PRAGMA writable_schema = ON;
         UPDATE sqlite_master SET rootpage = (SELECT rootpage FROM sqlite_master
             WHERE name = 'records') WHERE name = 'entries'",
    )
    .unwrap();
    drop(conn);
    let file = node.exported("damaged.111");
    let before = node.files();
    let err = refused(node.import(&file));
    assert!(
        err.contains("node/state.db of the export: is damaged"),
        "{err}"
    );
    assert!(err.contains("nothing was replaced"), "{err}");
    assert_eq!(node.files(), before);
}

/// A store that does not open is refused, never skipped; one that was never made is not missed, and
/// an import without it leaves the node's own.
#[test]
fn a_damaged_store_is_refused_and_an_absent_one_is_not_needed() {
    let node = Node::new();
    let root = node.root.path();
    let file = node.file("a.111");
    assert!(refused(node.export(&file)).contains("no store to export"));

    fill(root, "one").0.close(LAST).unwrap();
    let state = fs::read(node.at("node/state.db")).unwrap();
    fs::write(node.at("node/state.db"), vec![9; 8192]).unwrap();
    let err = refused(node.export(&file));
    assert!(
        err.contains("node/state.db cannot be read, so nothing was exported"),
        "{err}"
    );
    assert_eq!(fs::read_dir(node.out.path()).unwrap().count(), 0);

    fs::remove_file(node.at("node/state.db")).unwrap();
    ok(node.export(&file));
    fs::write(node.at("node/state.db"), state).unwrap();
    let said = ok(node.import(&file));
    assert!(!said.contains("node/state.db"), "{said}");
    assert_eq!(record(root).as_deref(), Some("one"));

    let err = refused(node.export(&file));
    assert!(
        err.contains("exists; an export never replaces a file"),
        "{err}"
    );
}

/// Send `signal` once `started`.
fn stop(mut verb: Child, signal: libc::c_int, started: impl Fn() -> bool) -> Output {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !started() {
        assert!(Instant::now() < deadline && verb.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(1));
    }
    // SAFETY: a signal to a child that has not been waited for.
    unsafe { libc::kill(verb.id() as libc::pid_t, signal) };
    verb.wait_with_output().unwrap()
}

/// Ctrl-C, or `kill`, in the middle: no export and nothing beside it, no staged file and the stores
/// as they were.
#[test]
fn a_verb_that_is_stopped_leaves_nothing() {
    // A background job of a script (a local CI run) is started without Ctrl-C, and a verb leaves such a
    // signal alone (`nohup`).
    // SAFETY: signal(2) with a default action touches no memory.
    unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    let node = Node::new();
    let root = node.root.path();
    let (fabric, own, _) = fill(root, "here");
    fabric.close(LAST).unwrap();
    // Large enough to be caught in the middle, and no disk space until it is exported.
    let data = node.at(&format!("fabric/blobs/{own}/data"));
    let small = fs::read(&data).unwrap();
    let grow = |mib: u64| {
        let file = fs::OpenOptions::new().write(true).open(&data).unwrap();
        file.set_len(mib << 20).unwrap();
    };
    let start = |mut c: Command| {
        c.stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    };
    grow(64);
    let file = node.exported("a.111");
    grow(4096);
    let names = || -> Vec<_> {
        let dir = fs::read_dir(node.out.path()).unwrap();
        dir.map(|e| e.unwrap().file_name()).collect()
    };
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let verb = start(node.command("export", "--out", &node.file("b.111")));
        let err = refused(stop(verb, signal, || names().len() > 1));
        assert!(err.contains("stopped"), "{err}");
        assert_eq!(names(), ["a.111"]);
    }

    fs::write(&data, small).unwrap();
    let before = node.files();
    let staging = node.at("fabric/blobs/.tmp-import");
    let verb = start(node.command("import", "--from", &file));
    let err = refused(stop(verb, libc::SIGINT, || staging.exists()));
    assert!(
        err.contains("nothing was replaced") && err.contains("stopped"),
        "{err}"
    );
    assert!(!staging.exists());
    assert_eq!(node.files(), before);
}
