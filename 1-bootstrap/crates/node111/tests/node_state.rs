//! Layer 8 row D2 (`os/8-storage/README.md` §2.2 rules 1 to 9; G13 (1) and (13); §19): the
//! node-state store `<root>/node/state.db` on a scratch root, through its public handle, as the
//! daemon uses it: the modes and the key through `KeyProvider::key_for`, a plaintext file and a
//! wrong key refused, the store opened on use and closed on the idle pass (a turn spanning passes
//! keeps it open), a read-only open that changes neither the file nor its WAL (a first write cut
//! short included: a read never migrates), a non-empty WAL as the unclean signal, a newer
//! `user_version` unavailable with its reason, a damaged page closing it for the run, and the
//! daemon's start keying it from the identity it holds, with no fabric, closed by the real
//! housekeeping pass.
//!
//! Row D17 (§13.6 (1), (2); G13 (8), its last clause): the migration window at that start. A newer
//! build, stood in for by a longer migration list, copies and migrates the store before `READY=1`
//! and the idle pass closes it; the version read of every other start changes no byte; a copy that
//! fails leaves the store to the next start, never to a use; the unclean signal outlives the copy
//! that empties the WAL; `111 daemon` itself reports health after both stores' windows; and after a
//! kill at any moment both releases open what is there.
//!
//! A "turn" here is the write row D5 makes on `done`: the turn's messages appended to the
//! conversation's stream and its head re-put, each with a new `seq`, in one NORMAL transaction.

use mesh111::keys::{
    derive_tagged_key, KeyError, KeyMode, KeyProvider, ModeS, ModeT, StoreKey, NODE_STATE_KDF_TAG,
    STORE_KDF_TAG,
};
use mesh111::store::{open_encrypted, OpenParams, Store, StoreError};
use node111::daemon::housekeeping::{self, PassCtx};
use node111::daemon::state::{
    self, companion, db_path, schema, Durability, NodeState, Reason, StateError, StoreState,
};
use node111::daemon::storage::settings::{self, StorageStore, UpdateWithoutCopy};
use node111::daemon::{watchdog, DaemonLayout};
use node111::probation::Journal;
use rusqlite::params;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// `5-messaging/test-vectors/layer8/node-state-kdf.json`, case 1: the Mode S secret, the NodeId
/// and the node-state key they derive under `111/node-state/v1`.
const VECTOR_SECRET: [u8; 32] = {
    let mut s = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        s[i] = i as u8;
        i += 1;
    }
    s
};
const VECTOR_NODE: [u8; 32] = {
    let mut n = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        n[i] = 0xa0 + (i % 16) as u8;
        i += 1;
    }
    n
};
const VECTOR_KEY: &str = "f7baa8403a789e49454168ac665980ade729156bea6c819310c509f8d240fb7e";

fn unhex(s: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

/// A Mode S custody that records every tag it is asked for.
struct Recording {
    inner: ModeS,
    asked: Mutex<Vec<Vec<u8>>>,
}

impl Recording {
    fn vector() -> Recording {
        Recording {
            inner: ModeS::new(Zeroizing::new(VECTOR_SECRET), VECTOR_NODE),
            asked: Mutex::new(Vec::new()),
        }
    }
}

impl KeyProvider for Recording {
    fn mode(&self) -> KeyMode {
        self.inner.mode()
    }
    fn store_key(&self) -> Result<StoreKey, KeyError> {
        self.asked.lock().unwrap().push(STORE_KDF_TAG.to_vec());
        self.inner.store_key()
    }
    fn key_for(&self, tag: &[u8]) -> Result<StoreKey, KeyError> {
        self.asked.lock().unwrap().push(tag.to_vec());
        self.inner.key_for(tag)
    }
}

fn custody(seed: u8) -> ModeS {
    ModeS::new(Zeroizing::new([seed; 32]), [seed.wrapping_add(1); 32])
}

fn store(root: &Path, seed: u8) -> Arc<NodeState> {
    Arc::new(NodeState::new(root, &custody(seed)))
}

/// One turn (row D5's write on `done`): `msgs` appended to the conversation's stream and its head
/// re-put, each with a new `seq`, in one NORMAL transaction. Returns the head's `seq`.
fn turn(s: &NodeState, conv: &str, msgs: &[&[u8]]) -> i64 {
    s.write(Durability::Normal, |w| -> Result<i64, StateError> {
        let stream = format!("agent/conversations/{conv}");
        for m in msgs {
            let seq = w.next_seq()?;
            w.tx().execute(
                "INSERT INTO entries (ns, stream, seq, body)
                     VALUES ('agent/conversations', ?1, ?2, ?3)",
                params![stream, seq, m],
            )?;
        }
        let h = w.stamp()?;
        w.tx().execute(
            "INSERT INTO records (ns, id, seq, boot_id, mono_ms, wall, state, body)
                 VALUES ('agent/conversations', ?1, ?2, ?3, ?4, ?5, 'open', ?6)
                 ON CONFLICT (ns, id) DO UPDATE SET seq = excluded.seq,
                     boot_id = excluded.boot_id, mono_ms = excluded.mono_ms,
                     wall = excluded.wall, body = excluded.body",
            params![
                conv,
                h.seq,
                h.boot_id,
                h.mono_ms,
                h.wall,
                br#"{"title":"a conversation"}"#.as_slice()
            ],
        )?;
        Ok(h.seq)
    })
    .unwrap()
}

/// A history read (row D5's `GET /api/v1/chat/history`): the stream's messages, oldest first.
fn history(s: &NodeState, conv: &str) -> Result<Vec<Vec<u8>>, StateError> {
    s.read(|c| {
        let mut st =
            c.prepare("SELECT body FROM entries WHERE stream = ?1 ORDER BY seq LIMIT 1000")?;
        let rows = st.query_map([format!("agent/conversations/{conv}")], |r| r.get(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    })
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

/// Size and modification time (to the nanosecond), or `None` when the file is absent.
fn stamp_of(p: &Path) -> Option<(u64, i64, i64)> {
    std::fs::metadata(p)
        .ok()
        .map(|m| (m.len(), m.mtime(), m.mtime_nsec()))
}

/// The descriptors this process holds on files under `dir` (§19 "open files").
fn open_fds_under(dir: &Path) -> Vec<PathBuf> {
    let dir = dir.canonicalize().unwrap();
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter(|p| p.starts_with(&dir))
        .collect()
}

fn wal(root: &Path) -> PathBuf {
    companion(&db_path(root), "-wal")
}

fn shm(root: &Path) -> PathBuf {
    companion(&db_path(root), "-shm")
}

/// This process's resident set (`VmRSS`, kB), 0 when unreadable.
fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        })
        .unwrap_or(0)
}

/// Two passes with no use between them: the store is closed after them.
fn idle_passes(s: &NodeState) {
    s.on_pass();
    s.on_pass();
}

#[test]
fn g13_1_modes_and_the_key_through_key_for() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let keys = Recording::vector();
    let s = Arc::new(NodeState::new(root, &keys));
    assert_eq!(
        *keys.asked.lock().unwrap(),
        vec![NODE_STATE_KDF_TAG.to_vec()],
        "the key comes from key_for(\"111/node-state/v1\") alone, never store_key()"
    );
    assert!(
        !root.join(state::DIR).exists(),
        "nothing is created before a use"
    );
    turn(&s, "c1", &[b"hello", b"hi there"]);
    // §2.2 rule 1: node/ 0700, the file and its companions 0600, owned by the daemon's user
    assert_eq!(mode(&root.join(state::DIR)), 0o700);
    for p in [db_path(root), wal(root), shm(root)] {
        assert!(p.exists(), "{p:?} while open");
        assert_eq!(mode(&p), 0o600, "{p:?}");
        assert_eq!(
            std::fs::metadata(&p).unwrap().uid(),
            std::fs::metadata(root).unwrap().uid(),
            "{p:?} is the daemon user's"
        );
    }
    // §19: +3 open files while it is open (state.db, -wal, -shm), none once closed
    assert_eq!(open_fds_under(root).len(), 3, "{:?}", open_fds_under(root));
    idle_passes(&s);
    assert!(!s.is_open());
    assert!(
        open_fds_under(root).is_empty(),
        "{:?}",
        open_fds_under(root)
    );
    // the file opens with the vector's key: KDF(store_secret, "111/node-state/v1" ‖ NodeId)
    let key = StoreKey::from_bytes(unhex(VECTOR_KEY));
    let conn = open_encrypted(&db_path(root), &key).unwrap();
    let n: i64 = conn
        .query_row("SELECT count(*) FROM entries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2);
    drop(conn);
    let same = derive_tagged_key(NODE_STATE_KDF_TAG, &VECTOR_SECRET, &VECTOR_NODE).unwrap();
    assert_eq!(same.as_bytes(), key.as_bytes());
    // and not with the fabric store's key of the same custody
    let fabric = keys.inner.store_key().unwrap();
    assert!(matches!(
        open_encrypted(&db_path(root), &fabric),
        Err(StoreError::WrongKey)
    ));
}

#[test]
fn g13_1_a_plaintext_file_is_refused_and_left_as_it_is() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    std::fs::create_dir(root.join(state::DIR)).unwrap();
    std::fs::set_permissions(
        root.join(state::DIR),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    {
        let plain = rusqlite::Connection::open(db_path(root)).unwrap();
        plain
            .execute_batch(
                "CREATE TABLE records (x); INSERT INTO records VALUES ('a plaintext row');",
            )
            .unwrap();
    }
    let before = std::fs::read(db_path(root)).unwrap();
    let when = stamp_of(&db_path(root));
    let s = store(root, 1);
    for _ in 0..2 {
        match history(&s, "c1") {
            Err(StateError::Unavailable(Reason::Refused(why))) => {
                assert!(why.contains("this node's key"), "{why}");
            }
            other => panic!("a plaintext file must be refused, got {other:?}"),
        }
        assert!(matches!(
            s.write(Durability::Full, |_| -> Result<(), StateError> { Ok(()) }),
            Err(StateError::Unavailable(Reason::Refused(_)))
        ));
    }
    let st = s.status();
    assert_eq!(st.state, StoreState::Unavailable);
    assert!(st
        .reason
        .unwrap()
        .starts_with("node/state.db does not open: "));
    assert_eq!(
        std::fs::read(db_path(root)).unwrap(),
        before,
        "never overwritten"
    );
    assert_eq!(stamp_of(&db_path(root)), when);
    assert!(!wal(root).exists());
}

#[test]
fn g13_1_a_wrong_key_fails_on_page_1_and_writes_nothing() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let a = store(root, 1);
    turn(&a, "c1", &[b"mine"]);
    a.stop();
    let before = std::fs::read(db_path(root)).unwrap();
    let when = stamp_of(&db_path(root));
    // another node's key: refused at the first read, which decrypts page 1
    assert!(matches!(
        open_encrypted(
            &db_path(root),
            &custody(2).key_for(NODE_STATE_KDF_TAG).unwrap()
        ),
        Err(StoreError::WrongKey)
    ));
    let b = store(root, 2);
    assert!(matches!(
        history(&b, "c1"),
        Err(StateError::Unavailable(Reason::Refused(_)))
    ));
    assert!(matches!(
        b.load_totals(),
        Err(StateError::Unavailable(Reason::Refused(_)))
    ));
    assert_eq!(b.status().state, StoreState::Unavailable);
    assert_eq!(std::fs::read(db_path(root)).unwrap(), before);
    assert_eq!(stamp_of(&db_path(root)), when);
    assert!(!wal(root).exists() && !shm(root).exists());
    // the right key still reads it
    let a = store(root, 1);
    assert_eq!(history(&a, "c1").unwrap(), vec![b"mine".to_vec()]);
}

#[test]
fn mode_t_and_no_identity_leave_it_unavailable_with_no_key() {
    let t = tempfile::tempdir().unwrap();
    for s in [
        NodeState::new(t.path(), &ModeT),
        NodeState::without_key(t.path(), "no identity is loaded"),
    ] {
        assert!(matches!(
            history(&s, "c1"),
            Err(StateError::Unavailable(Reason::NoKey(_)))
        ));
        let st = s.status();
        assert_eq!(st.state, StoreState::Unavailable);
        assert!(st.reason.unwrap().contains("has no key"));
    }
    assert!(!t.path().join(state::DIR).exists());
}

#[test]
fn opened_on_use_and_closed_on_the_first_idle_pass() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let s = store(root, 3);
    assert_eq!(s.status().state, StoreState::Closed);
    s.on_pass();
    assert!(!s.is_open(), "a pass opens nothing");
    turn(&s, "c1", &[b"a"]);
    assert_eq!(s.status().state, StoreState::Open);
    s.on_pass();
    assert!(s.is_open(), "used since the previous pass");
    s.on_pass();
    assert!(
        !s.is_open(),
        "the first pass with no use since the previous one"
    );
    assert_eq!(s.status().state, StoreState::Closed);
    assert!(
        !wal(root).exists(),
        "the close's TRUNCATE checkpoint leaves no WAL"
    );
    assert!(!shm(root).exists());
    assert!(open_fds_under(root).is_empty());
    // a read is a use too
    assert_eq!(history(&s, "c1").unwrap().len(), 1);
    assert!(s.is_open());
    idle_passes(&s);
    assert!(!s.is_open());
}

#[test]
fn a_turn_spanning_two_passes_keeps_it_open() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let s = store(root, 4);
    turn(&s, "c1", &[b"first"]);
    idle_passes(&s);
    assert!(!s.is_open());
    // the turn starts: its history read, then a model answer that takes passes
    let in_flight = s.hold();
    assert_eq!(history(&s, "c1").unwrap().len(), 1);
    for _ in 0..3 {
        s.on_pass();
        assert!(s.is_open(), "a turn in flight is a use on every pass");
    }
    // `done`: the turn's messages appended, then the turn ends
    turn(&s, "c1", &[b"question", b"answer"]);
    drop(in_flight);
    s.on_pass();
    assert!(s.is_open(), "the turn's end is a use");
    s.on_pass();
    assert!(!s.is_open());
    assert_eq!(history(&s, "c1").unwrap().len(), 3);
}

#[test]
fn g13_13_a_read_only_open_leaves_state_db_and_its_wal_unchanged() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let s = store(root, 5);
    turn(&s, "c1", &[b"kept", b"also kept"]);
    s.stop();
    drop(s);
    let db_before = stamp_of(&db_path(root)).expect("state.db");
    assert_eq!(stamp_of(&wal(root)), None, "a clean close leaves no WAL");
    // a daemon start: the status read (the totals not known yet), then a history read
    let s = store(root, 5);
    assert_eq!(s.totals(), None);
    let totals = s.load_totals().unwrap();
    assert_eq!(totals["agent/conversations"].rows, 3);
    assert!(s.is_open());
    assert_eq!(history(&s, "c1").unwrap().len(), 2);
    assert_eq!(
        stamp_of(&db_path(root)),
        Some(db_before),
        "nothing written while open"
    );
    assert!(
        stamp_of(&wal(root)).is_none_or(|(len, _, _)| len == 0),
        "nothing in the WAL"
    );
    idle_passes(&s);
    assert!(!s.is_open());
    assert_eq!(
        stamp_of(&db_path(root)),
        Some(db_before),
        "nor at the close"
    );
    assert_eq!(stamp_of(&wal(root)), None);
    assert!(!s.take_unclean());
    assert_eq!(s.status().file_bytes, Some(db_before.0));
}

#[test]
fn a_non_empty_wal_is_the_unclean_signal_and_a_clean_close_leaves_none() {
    let t = tempfile::tempdir().unwrap();
    let (live, crashed) = (t.path().join("live"), t.path().join("crashed"));
    std::fs::create_dir(&live).unwrap();
    let s = store(&live, 6);
    turn(&s, "c1", &[b"written before the power cut"]);
    // the power cut: the files as the disk holds them while the store is open
    std::fs::create_dir_all(crashed.join(state::DIR)).unwrap();
    std::fs::copy(db_path(&live), db_path(&crashed)).unwrap();
    std::fs::copy(wal(&live), wal(&crashed)).unwrap();
    assert!(std::fs::metadata(wal(&crashed)).unwrap().len() > 0);
    let after = store(&crashed, 6);
    assert!(!after.take_unclean(), "no signal before an open");
    assert_eq!(
        history(&after, "c1").unwrap(),
        vec![b"written before the power cut".to_vec()],
        "the WAL's commit is kept"
    );
    assert!(
        after.take_unclean(),
        "a non-empty state.db-wal before the open"
    );
    assert!(!after.take_unclean(), "handed over once");
    // its clean close leaves no WAL, so the next open finds no signal
    idle_passes(&after);
    assert!(!wal(&crashed).exists());
    history(&after, "c1").unwrap();
    assert!(!after.take_unclean());
    idle_passes(&after);
    // and the live store's own clean close leaves none either
    idle_passes(&s);
    assert!(!wal(&live).exists());
    let again = store(&live, 6);
    history(&again, "c1").unwrap();
    assert!(!again.take_unclean());
}

#[test]
fn a_newer_user_version_is_unavailable_with_the_reason_and_the_file_kept() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let s = store(root, 7);
    turn(&s, "c1", &[b"a"]);
    s.stop();
    {
        // a later release migrated this file to schema 2
        let key = custody(7).key_for(NODE_STATE_KDF_TAG).unwrap();
        let conn = open_encrypted(&db_path(root), &key).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
    }
    let before = std::fs::read(db_path(root)).unwrap();
    let when = stamp_of(&db_path(root));
    let s = store(root, 7);
    match history(&s, "c1") {
        Err(StateError::Unavailable(Reason::NewerSchema { found, supported })) => {
            assert_eq!((found, supported), (2, 1));
        }
        other => panic!("a newer user_version must be refused, got {other:?}"),
    }
    let st = s.status();
    assert_eq!(st.state, StoreState::Unavailable);
    assert_eq!(
        st.reason.as_deref(),
        Some(
            "node/state.db was written by a newer release (schema 2; this release reads up \
             to 1)"
        )
    );
    // every caller reads it, and none touches the file again
    assert!(matches!(
        s.write(Durability::Full, |_| -> Result<(), StateError> { Ok(()) }),
        Err(StateError::Unavailable(Reason::NewerSchema { .. }))
    ));
    assert!(matches!(
        s.load_totals(),
        Err(StateError::Unavailable(Reason::NewerSchema { .. }))
    ));
    assert!(!s.is_open());
    assert_eq!(
        std::fs::read(db_path(root)).unwrap(),
        before,
        "never downgraded"
    );
    assert_eq!(stamp_of(&db_path(root)), when);
    assert!(
        !wal(root).exists() && !shm(root).exists(),
        "the open's own -wal and -shm gone"
    );
    // a newer release's crash: its last commit only in the WAL, which the refusal keeps as it is
    let crashed = t.path().join("crashed");
    std::fs::create_dir_all(crashed.join(state::DIR)).unwrap();
    {
        let key = custody(7).key_for(NODE_STATE_KDF_TAG).unwrap();
        let conn = open_encrypted(&db_path(root), &key).unwrap();
        conn.execute("INSERT INTO meta (key, value) VALUES ('newer', 1)", [])
            .unwrap();
        std::fs::copy(db_path(root), db_path(&crashed)).unwrap();
        std::fs::copy(wal(root), wal(&crashed)).unwrap();
    }
    let db = std::fs::read(db_path(&crashed)).unwrap();
    let log = std::fs::read(wal(&crashed)).unwrap();
    assert!(!log.is_empty());
    let s = store(&crashed, 7);
    assert!(matches!(
        history(&s, "c1"),
        Err(StateError::Unavailable(Reason::NewerSchema { .. }))
    ));
    assert!(s.take_unclean(), "the signal was seen");
    assert_eq!(
        std::fs::read(db_path(&crashed)).unwrap(),
        db,
        "nothing checkpointed in"
    );
    assert_eq!(
        std::fs::read(wal(&crashed)).unwrap(),
        log,
        "the WAL kept for its release"
    );
}

/// `bytes` in a new file `p`, 0600 as the store makes its files.
fn write_0600(p: &Path, bytes: &[u8]) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p)
        .unwrap();
    f.write_all(bytes).unwrap();
}

/// A first write cut short (§2.2 rules 7 and 9): mesh111's open made `state.db` and the v1
/// migration did not commit, a power cut or a full disk. The file is empty (created, then nothing),
/// holds the one header page that open writes, or holds that page with the migration's frames in
/// its WAL and their commit frame cut off. A status read and a history read see an empty store and
/// leave the file and its WAL as they were (a cut WAL is still the unclean signal); the next write
/// migrates the file.
#[test]
fn g13_13_a_store_whose_first_write_did_not_commit_reads_empty_and_is_left_as_it_is() {
    let t = tempfile::tempdir().unwrap();
    let seed = 9;
    let key = custody(seed).key_for(NODE_STATE_KDF_TAG).unwrap();
    let roots: Vec<PathBuf> = ["empty", "header", "cut"]
        .iter()
        .map(|n| t.path().join(n))
        .collect();
    for root in &roots {
        std::fs::create_dir_all(root.join(state::DIR)).unwrap();
        std::fs::set_permissions(
            root.join(state::DIR),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    // mesh111's open creates the file 0600 before SQLite touches it
    write_0600(&db_path(&roots[0]), b"");
    // then SQLite writes its header page (auto_vacuum, WAL), and no migration ran
    drop(open_encrypted(&db_path(&roots[1]), &key).unwrap());
    assert_eq!(std::fs::metadata(db_path(&roots[1])).unwrap().len(), 4096);
    // that page on disk, the migration's frames in the WAL without their commit frame
    {
        let whole = t.path().join("whole");
        let conn = open_encrypted(&db_path(&whole), &key).unwrap();
        write_0600(
            &db_path(&roots[2]),
            &std::fs::read(db_path(&whole)).unwrap(),
        );
        state::schema::migrate(&conn).unwrap();
        let log = std::fs::read(wal(&whole)).unwrap();
        const FRAME: usize = 24 + 4096;
        assert!(
            log.len() >= 32 + 2 * FRAME && (log.len() - 32).is_multiple_of(FRAME),
            "{}",
            log.len()
        );
        write_0600(&wal(&roots[2]), &log[..log.len() - FRAME]);
    }
    for root in &roots {
        let db = std::fs::read(db_path(root)).unwrap();
        let when = stamp_of(&db_path(root));
        let log = std::fs::read(wal(root)).ok();
        let s = store(root, seed);
        // a daemon start: the status read (the totals not known yet), then a history read
        assert!(s.load_totals().unwrap().is_empty(), "{root:?}");
        assert!(history(&s, "c1").unwrap().is_empty(), "{root:?}");
        assert!(!s.is_open(), "{root:?}: nothing kept open");
        let st = s.status();
        assert_eq!(
            (st.state, st.reason),
            (StoreState::Closed, None),
            "{root:?}"
        );
        assert_eq!(
            std::fs::read(db_path(root)).unwrap(),
            db,
            "{root:?}: not migrated by a read"
        );
        assert_eq!(stamp_of(&db_path(root)), when, "{root:?}");
        assert_eq!(
            std::fs::read(wal(root)).ok(),
            log,
            "{root:?}: its WAL as it was"
        );
        assert_eq!(
            s.take_unclean(),
            log.is_some(),
            "{root:?}: a cut WAL is the unclean signal"
        );
        if log.is_none() {
            assert!(!shm(root).exists(), "{root:?}");
        }
        assert!(open_fds_under(root).is_empty(), "{root:?}");
        // the next write migrates it
        turn(&s, "c1", &[b"the first turn that commits"]);
        assert_eq!(
            history(&s, "c1").unwrap(),
            vec![b"the first turn that commits".to_vec()],
            "{root:?}"
        );
        idle_passes(&s);
        assert!(!s.is_open());
        assert!(!wal(root).exists(), "{root:?}");
    }
}

/// A damaged page the open reads (§2.2 rule 8): `ns_totals`' page, read at the first open after a
/// start, fails its HMAC. The store is refused for the run, with the reason every caller reads, and
/// nothing is written; it is not opened again, even once the file reads whole (row D18 moves a
/// damaged file aside, §13.7). The next start reads the whole file.
#[test]
fn a_damaged_page_the_open_reads_closes_the_store_for_the_run() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let seed = 10;
    let s = store(root, seed);
    turn(&s, "c1", &[b"a message"]);
    s.stop();
    drop(s);
    let page: i64 = {
        let key = custody(seed).key_for(NODE_STATE_KDF_TAG).unwrap();
        let conn = open_encrypted(&db_path(root), &key).unwrap();
        conn.query_row(
            "SELECT rootpage FROM sqlite_master WHERE name = 'ns_totals'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let whole = std::fs::read(db_path(root)).unwrap();
    let mut damaged = whole.clone();
    damaged[usize::try_from(page - 1).unwrap() * 4096 + 2048] ^= 0xff;
    std::fs::write(db_path(root), &damaged).unwrap();
    let when = stamp_of(&db_path(root));
    let s = store(root, seed);
    match s.load_totals() {
        Err(StateError::Unavailable(r @ Reason::Refused(_))) => assert!(r.is_sticky()),
        other => panic!("a damaged page must close the store for the run, got {other:?}"),
    }
    let st = s.status();
    assert_eq!(st.state, StoreState::Unavailable);
    assert!(st
        .reason
        .unwrap()
        .starts_with("node/state.db does not open: "));
    assert_eq!(
        std::fs::read(db_path(root)).unwrap(),
        damaged,
        "nothing written"
    );
    assert_eq!(stamp_of(&db_path(root)), when);
    assert!(!wal(root).exists() && !shm(root).exists());
    // closed for the run: every later use reads the reason and opens nothing
    std::fs::write(db_path(root), &whole).unwrap();
    assert!(matches!(
        history(&s, "c1"),
        Err(StateError::Unavailable(Reason::Refused(_)))
    ));
    assert!(matches!(
        s.write(Durability::Normal, |_| -> Result<(), StateError> { Ok(()) }),
        Err(StateError::Unavailable(Reason::Refused(_)))
    ));
    assert!(matches!(
        s.load_totals(),
        Err(StateError::Unavailable(Reason::Refused(_)))
    ));
    assert!(!s.is_open() && !wal(root).exists());
    // the next start opens the whole file
    let again = store(root, seed);
    assert_eq!(history(&again, "c1").unwrap(), vec![b"a message".to_vec()]);
}

/// The daemon's start (`daemon/mod.rs`): the key derives from the identity the daemon holds, with
/// no fabric started; the store is current, the real housekeeping pass (§4.3 step 7) closes it,
/// and the start's end closes it too. No identity: no key.
#[test]
fn the_daemon_start_keys_it_from_its_identity_and_the_housekeeping_pass_closes_it() {
    let _one = one_start();
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let layout = DaemonLayout {
        root: root.to_path_buf(),
        etc: root.join("etc"),
    };
    let id = node111::identity::generate(&root.join("identity")).unwrap();
    let started = state::start(&layout, Some(&id));
    let s = Arc::clone(started.store());
    assert!(state::current().is_some_and(|c| Arc::ptr_eq(&c, &s)));
    assert!(!root.join(state::DIR).exists(), "the start opens nothing");
    turn(&s, "c1", &[b"through the daemon's store"]);
    let mut ctx = PassCtx::default();
    housekeeping::pass(&mut ctx);
    assert!(s.is_open());
    housekeeping::pass(&mut ctx);
    assert!(!s.is_open(), "the housekeeping pass's step 7 closed it");
    // the key: KDF(store_secret of the identity, "111/node-state/v1" ‖ NodeId)
    let secret =
        node111::daemon::fabric::sealer::store_secret_from(&id.keyset().to_bytes()).unwrap();
    let key = derive_tagged_key(NODE_STATE_KDF_TAG, &secret, &id.node_id.to_bytes()).unwrap();
    let conn = open_encrypted(&db_path(root), &key).unwrap();
    let n: i64 = conn
        .query_row("SELECT count(*) FROM entries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    drop(conn);
    // the daemon's end closes it and leaves no WAL
    history(&s, "c1").unwrap();
    assert!(s.is_open());
    drop(started);
    assert!(!s.is_open());
    assert!(!wal(root).exists());
    assert!(state::current().is_none());
    // no identity loaded: no key, the store unavailable with the reason
    let keyless = state::start(&layout, None);
    let st = keyless.store().status();
    assert_eq!(st.state, StoreState::Unavailable);
    assert_eq!(
        st.reason.as_deref(),
        Some("the node-state store has no key: no identity is loaded")
    );
}

/// The tests that make a store current ([`state::start`]) run one at a time: a process has one.
fn one_start() -> MutexGuard<'static, ()> {
    static STARTS: Mutex<()> = Mutex::new(());
    STARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The migration list of a newer build: this one's, and one step more.
fn next_build() -> &'static [&'static str] {
    static LIST: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        let mut list = schema::MIGRATIONS.to_vec();
        list.push("CREATE TABLE next_build (id INTEGER PRIMARY KEY) STRICT;");
        list
    });
    &LIST
}

/// That of a build whose second new step fails: what a kill between its two steps leaves.
fn cut_build() -> &'static [&'static str] {
    static LIST: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        let mut list = next_build().to_vec();
        list.push("INSERT INTO no_such_table VALUES (1);");
        list
    });
    &LIST
}

/// That of a build whose migration takes some hundred milliseconds.
fn slow_build() -> &'static [&'static str] {
    static LIST: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        let mut list = next_build().to_vec();
        list.push(
            "CREATE TABLE slow_step (n INTEGER) STRICT;
             INSERT INTO slow_step WITH RECURSIVE c(n) AS
                 (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 1500000)
                 SELECT max(n) FROM c;",
        );
        list
    });
    &LIST
}

fn build(root: &Path, seed: u8, migrations: &'static [&'static str]) -> Arc<NodeState> {
    Arc::new(NodeState::new_as(root, &custody(seed), migrations))
}

/// `state.db.pre-v<N>`, N what `migrations` writes.
fn copy_of(root: &Path, migrations: &[&str]) -> PathBuf {
    companion(&db_path(root), &format!(".pre-v{}", migrations.len()))
}

fn unclean_mark(root: &Path) -> PathBuf {
    root.join(state::DIR).join(state::UNCLEAN_FILE)
}

/// The `user_version` of a store file nothing holds open.
fn version_of(db: &Path, key: &StoreKey) -> usize {
    let conn = open_encrypted(db, key).unwrap();
    let v: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    conn.close().map_err(|(_, e)| e).unwrap();
    usize::try_from(v).unwrap()
}

fn key_of(seed: u8) -> StoreKey {
    custody(seed).key_for(NODE_STATE_KDF_TAG).unwrap()
}

/// `node/` of `from` as the disk holds it now, under a new root `to`.
fn copy_node(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.join(state::DIR)).unwrap();
    for e in std::fs::read_dir(from.join(state::DIR)).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), to.join(state::DIR).join(e.file_name())).unwrap();
    }
}

/// A store of this build under `root` with one message, as a power cut left it: its commit in the
/// WAL only.
fn a_cut_store(root: &Path, seed: u8, message: &[u8]) {
    let t = tempfile::tempdir().unwrap();
    let s = store(t.path(), seed);
    turn(&s, "c1", &[message]);
    copy_node(t.path(), root);
    std::fs::remove_file(shm(root)).unwrap();
    assert!(std::fs::metadata(wal(root)).unwrap().len() > 0);
}

const CHILD: &str = "NODE111_TEST_CHILD";

/// This test binary running `test` alone, `CHILD` set to `value`.
fn child(test: &str, value: &std::ffi::OsStr) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", test])
        .env(CHILD, value)
        .stdout(Stdio::null());
    c
}

/// `start` run with systemd's socket (in `dir`), and what it sent up to `READY=1`.
fn until_ready(dir: &Path, start: &mut Command) -> std::io::Result<(Vec<String>, Child)> {
    let path = dir.join("notify");
    let socket = std::os::unix::net::UnixDatagram::bind(&path)?;
    socket.set_read_timeout(Some(Duration::from_secs(60)))?;
    let mut started = start.env("NOTIFY_SOCKET", &path).spawn()?;
    let mut sent: Vec<String> = Vec::new();
    let mut buf = [0u8; 256];
    while sent.last().is_none_or(|m| m != "READY=1") {
        let Ok(n) = socket.recv(&mut buf) else {
            let _ = started.kill();
            panic!("no READY=1 after {sent:?}: {:?}", started.wait());
        };
        sent.push(String::from_utf8_lossy(&buf[..n]).trim().to_string());
    }
    Ok((sent, started))
}

fn extends(m: &&String) -> bool {
    m.starts_with("EXTEND_TIMEOUT_USEC=")
}

/// G13 (8), last clause; §13.6 (1); R8: a newer build takes the copy and migrates at its first
/// start, before `READY=1`, with no chat turn or other use, and the next idle pass closes the
/// store. The unit's start timeout is extended from before the first byte. (The start runs in a
/// child, whose environment names systemd's socket.)
#[test]
fn g13_8_a_newer_build_copies_and_migrates_at_its_first_start_before_ready() {
    let name = "g13_8_a_newer_build_copies_and_migrates_at_its_first_start_before_ready";
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    if std::env::var_os(CHILD).is_none() {
        let (sent, mut started) = until_ready(root, &mut child(name, "1".as_ref())).unwrap();
        assert!(started.wait().unwrap().success());
        assert!(sent.iter().filter(extends).count() >= 2, "{sent:?}");
        return;
    }
    let layout = DaemonLayout {
        root: root.to_path_buf(),
        etc: root.join("etc"),
    };
    let id = node111::identity::generate(&root.join("identity")).unwrap();
    let secret =
        node111::daemon::fabric::sealer::store_secret_from(&id.keyset().to_bytes()).unwrap();
    let key = derive_tagged_key(NODE_STATE_KDF_TAG, &secret, &id.node_id.to_bytes()).unwrap();
    // the last release's store
    let setup = NodeState::new(root, &ModeS::new(secret, id.node_id.to_bytes()));
    turn(&setup, "c1", &[b"written by the last release"]);
    drop(setup);
    let started = state::start_as(&layout, Some(&id), next_build());
    watchdog::ready();
    let s = Arc::clone(started.store());
    assert!(s.is_open(), "migrated, no use of it yet");
    assert_eq!(s.unavailable(), None);
    let copy = copy_of(root, next_build());
    assert_eq!(mode(&copy), 0o600);
    let mut ctx = PassCtx::default();
    housekeeping::pass(&mut ctx);
    housekeeping::pass(&mut ctx);
    assert!(!s.is_open(), "the idle pass closed it");
    assert!(open_fds_under(&root.join(state::DIR)).is_empty());
    assert_eq!(version_of(&db_path(root), &key), next_build().len());
    assert_eq!(version_of(&copy, &key), schema::MIGRATIONS.len());
    assert_eq!(
        history(&s, "c1").unwrap(),
        [b"written by the last release".to_vec()]
    );
    drop(started);
    // its next start finds the store current: nothing is copied and nothing stays open
    let kept = stamp_of(&copy);
    let started = state::start_as(&layout, Some(&id), next_build());
    assert!(!started.store().is_open());
    assert_eq!(stamp_of(&copy), kept);
}

/// The fabric store of the last release (schema v4) under `root`, closed.
fn a_v4_fabric(root: &Path, keys: &ModeS) {
    let params = OpenParams {
        announce_last: 0,
        restore_floor_set: false,
    };
    let dir = root.join("fabric");
    let (store, _) = Store::open_with(&dir, keys, &params).unwrap();
    store.close(0).unwrap();
    let db = dir.join(mesh111::store::DB_FILE);
    let conn = open_encrypted(&db, &keys.store_key().unwrap()).unwrap();
    conn.execute_batch(
        "DROP TABLE custody_totals;
         DROP TRIGGER custody_totals_insert;
         DROP TRIGGER custody_totals_delete;
         DROP TRIGGER custody_totals_update;
         DROP INDEX custody_open_by_dest;
         DROP INDEX custody_forward_open;
         DROP INDEX custody_committed;
         DROP INDEX custody_forward_open_by_dest;
         PRAGMA user_version = 4;",
    )
    .unwrap();
    conn.close().map_err(|(_, e)| e).unwrap();
}

/// §13.6 (1) in the daemon's own start, `111 daemon` as the unit runs it: the heartbeat that extends
/// the start beats before the first window opens, and `READY=1` comes after every window has closed,
/// the last release's fabric store copied and migrated in its own. In a network namespace of
/// its own, so it binds and asks nothing outside; skipped (printed) only where the box offers none.
#[test]
fn the_daemon_beats_before_the_stores_windows_and_reports_health_after_them() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    std::fs::create_dir_all(root.join("state")).unwrap();
    let id = node111::identity::generate(&root.join("identity")).unwrap();
    let keys = node111::daemon::fabric::sealer::node_state_keys(&id).unwrap();
    a_v4_fabric(&root, &keys);
    // what the start does before the stores: it looks for a python, and this one takes its time
    let python = t.path().join("python3");
    std::fs::write(&python, "#!/bin/sh\n/bin/sleep 0.5\nexit 1\n").unwrap();
    std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_111"));
    daemon
        .arg("daemon")
        .env_clear()
        .env("NODE111_ROOT", &root)
        .env("HOME", t.path())
        .env("PATH", t.path())
        .stdout(Stdio::null());
    // SAFETY: geteuid(2) and unshare(2) are async-signal-safe and touch no memory.
    unsafe {
        daemon.pre_exec(|| {
            let user = match libc::geteuid() {
                0 => 0,
                _ => libc::CLONE_NEWUSER,
            };
            match libc::unshare(user | libc::CLONE_NEWNET) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            }
        });
    }
    let (sent, mut started) = match until_ready(t.path(), &mut daemon) {
        Ok(run) => run,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return eprintln!("SKIPPED: no network namespace: {e}")
        }
        Err(e) => panic!("{e}"),
    };
    let copied = root.join("fabric/store.db.pre-v5").exists();
    started.kill().unwrap();
    started.wait().unwrap();
    assert!(copied, "at READY=1: {sent:?}");
    let db = root.join("fabric").join(mesh111::store::DB_FILE);
    assert_eq!(version_of(&db, &keys.store_key().unwrap()), 5);
    // each window extends as it opens and as it closes: the presence reader's environment (security.md
    // S7) and the two stores
    assert_eq!(sent.iter().filter(extends).count(), 6, "{sent:?}");
    let beat = sent.iter().position(|m| m == "WATCHDOG=1").unwrap();
    assert!(
        beat < sent.iter().position(|m| extends(&m)).unwrap(),
        "{sent:?}"
    );
}

/// G13 (13) at the start: the version is read and nothing is written, neither to a clean file nor
/// to the WAL a crash left, whose signal waits for the first use.
#[test]
fn g13_13_the_version_read_at_a_start_changes_neither_the_file_nor_its_wal() {
    for cut in [false, true] {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        a_cut_store(root, 9, b"kept");
        if !cut {
            let s = store(root, 9);
            history(&s, "c1").unwrap();
            idle_passes(&s);
            assert!(!wal(root).exists());
        }
        let held = || {
            [db_path(root), wal(root)]
                .map(|p| (stamp_of(&p), std::fs::read(&p).unwrap_or_default()))
        };
        let before = held();
        let s = store(root, 9);
        let t0 = Instant::now();
        s.migrate_at_start();
        eprintln!(
            "D17 figure: the version read at a start {:.2} ms (cut: {cut}; this box)",
            t0.elapsed().as_secs_f64() * 1e3
        );
        assert!(held() == before, "cut: {cut}");
        assert!(!s.is_open());
        assert_eq!(s.status().state, StoreState::Closed);
        assert!(open_fds_under(root).is_empty());
        assert!(!copy_of(root, schema::MIGRATIONS).exists() && !unclean_mark(root).exists());
        assert!(!s.take_unclean());
        assert_eq!(history(&s, "c1").unwrap(), [b"kept".to_vec()]);
        assert_eq!(s.take_unclean(), cut);
    }
    // no store: nothing is made
    let t = tempfile::tempdir().unwrap();
    store(t.path(), 9).migrate_at_start();
    assert!(!t.path().join(state::DIR).exists());
}

/// §13.7: the copy folds the WAL that says the last run ended uncleanly. The signal outlives it
/// until the store's next clean close, through a window that is cut, and a clean store gets none.
#[test]
fn the_unclean_signal_outlives_the_copy_that_empties_the_wal() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    a_cut_store(root, 10, b"kept");
    let s = build(root, 10, cut_build());
    s.migrate_at_start();
    assert!(s.unavailable().is_some(), "its last step fails");
    assert!(s.take_unclean());
    drop(s);
    assert_eq!(version_of(&db_path(root), &key_of(10)), next_build().len());
    assert!(!wal(root).exists(), "nothing in the WAL says it any more");
    assert_eq!(mode(&unclean_mark(root)), 0o600);
    // N's next start, its migration whole
    let s = build(root, 10, slow_build());
    s.migrate_at_start();
    assert_eq!(s.unavailable(), None);
    assert!(s.take_unclean());
    idle_passes(&s);
    assert!(!unclean_mark(root).exists(), "a clean close");
    history(&s, "c1").unwrap();
    assert!(!s.take_unclean());
    drop(s);
    // a store closed cleanly is copied with no signal made
    let t = tempfile::tempdir().unwrap();
    let s = store(t.path(), 10);
    turn(&s, "c1", &[b"kept"]);
    idle_passes(&s);
    let s = build(t.path(), 10, cut_build());
    s.migrate_at_start();
    assert!(!s.take_unclean() && !unclean_mark(t.path()).exists());
}

/// §13.6 (1): a copy that cannot be kept leaves the store as it was, closed for the run with a reason
/// that is not the store's: no use copies or migrates it once the cause is gone, the next start does.
/// One the disk has no room for is not begun.
#[test]
fn a_copy_that_fails_leaves_the_store_as_it_was_for_the_next_start() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    a_cut_store(root, 11, b"kept");
    let s = store(root, 11);
    history(&s, "c1").unwrap();
    idle_passes(&s);
    drop(s);
    let copy = copy_of(root, next_build());
    let whole = std::fs::read(db_path(root)).unwrap();
    // the start fails for `why`, and `mended` ends the cause under the running daemon
    let failed = |why: &str, mended: &dyn Fn()| {
        let s = build(root, 11, next_build());
        s.migrate_at_start();
        let reason = s.unavailable().unwrap();
        assert!(matches!(reason, Reason::NotMigrated(_)), "{reason:?}");
        let text = reason.to_string();
        assert!(
            text.contains(why) && text.contains("the next start"),
            "{text}"
        );
        mended();
        assert_eq!(std::fs::read(db_path(root)).unwrap(), whole);
        let held = stamp_of(&db_path(root));
        no_use_opens(&s, &reason);
        idle_passes(&s);
        no_use_opens(&s, &reason);
        assert_eq!(stamp_of(&db_path(root)), held);
        assert!(!copy.exists() && !wal(root).exists());
    };
    // longer than the disk has room for (a hole: it takes none itself)
    let free = node111::daemon::fabric::disk_space(root).unwrap().free;
    let file = std::fs::File::options()
        .write(true)
        .open(db_path(root))
        .unwrap();
    file.set_len(free + (1 << 30)).unwrap();
    // what a kill left of an earlier copy gives its room back all the same
    let cut = [".tmp", ".tmp-wal", ".tmp-shm"].map(|s| companion(&copy, s));
    for p in &cut {
        std::fs::write(p, b"cut").unwrap();
    }
    failed("no room", &|| {
        assert!(!copy.exists() && !cut.iter().any(|p| p.exists()));
        file.set_len(whole.len() as u64).unwrap();
    });
    // its name is held by something that is no copy
    std::fs::create_dir(&copy).unwrap();
    failed("not a file", &|| std::fs::remove_dir(&copy).unwrap());

    let s = build(root, 11, next_build());
    s.migrate_at_start();
    assert_eq!(s.unavailable(), None);
    assert_eq!(history(&s, "c1").unwrap(), [b"kept".to_vec()]);
    idle_passes(&s);
    assert_eq!(version_of(&db_path(root), &key_of(11)), next_build().len());
    assert_eq!(std::fs::read(&copy).unwrap(), whole);
}

/// Every call answers `reason`, and the store stays closed.
fn no_use_opens(s: &NodeState, reason: &Reason) {
    let answers = [
        history(s, "c1").map(|_| ()),
        s.write(Durability::Normal, |_| Ok(())),
        s.load_totals().map(|_| ()),
    ];
    for a in answers {
        assert!(
            matches!(&a, Err(StateError::Unavailable(r)) if r == reason),
            "{a:?}"
        );
    }
    assert!(!s.is_open());
}

/// §13.6 (1): nothing is migrated once the daemon reports health. A use that is the first to read an
/// older file's version (the start's own open failed before it could) leaves the file and the WAL a
/// crash left as they are.
#[test]
fn a_use_never_migrates_an_older_store() {
    for write in [false, true] {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        a_cut_store(root, 13, b"kept");
        let held =
            || [db_path(root), wal(root)].map(|p| (stamp_of(&p), std::fs::read(&p).unwrap()));
        let before = held();
        let s = build(root, 13, next_build());
        let used = match write {
            true => s.write(Durability::Normal, |_| Ok(())),
            false => history(&s, "c1").map(|_| ()),
        };
        let Err(StateError::Unavailable(reason @ Reason::NotMigrated(_))) = used else {
            panic!("write: {write}: {used:?}");
        };
        assert!(reason.to_string().contains("only a start"), "{reason}");
        no_use_opens(&s, &reason);
        assert!(held() == before, "write: {write}");
        assert!(!copy_of(root, next_build()).exists() && !unclean_mark(root).exists());
        assert_eq!(s.status().state, StoreState::Unavailable);
        // the next start
        let s = build(root, 13, next_build());
        s.migrate_at_start();
        assert_eq!(history(&s, "c1").unwrap(), [b"kept".to_vec()]);
    }
}

/// §13.6 (1), (2), (5) through the daemon's own start and housekeeping pass: an accepted
/// `update_without_copy` lets this release migrate with no copy; else the copy stands through the
/// probation; once the journal shows the release confirmed, the copy and the consent are gone.
#[test]
fn the_start_heeds_an_update_without_copy_and_the_pass_ends_the_window() {
    let _one = one_start();
    for accepted in [false, true] {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let layout = DaemonLayout {
            root: root.to_path_buf(),
            etc: root.join("etc"),
        };
        std::fs::create_dir(root.join("state")).unwrap();
        std::os::unix::fs::symlink("releases/2026.12.1", root.join("current")).unwrap();
        let id = node111::identity::generate(&root.join("identity")).unwrap();
        let started = state::start(&layout, Some(&id));
        turn(started.store(), "c1", &[b"kept"]);
        drop(started);
        let consent = UpdateWithoutCopy {
            release: "2026.12.1".into(),
            store: StorageStore::NodeState,
            hash: "a".repeat(64),
        };
        if accepted {
            settings::update(&layout.state_dir(), |s| {
                s.record_update_without_copy(&consent)
            })
            .unwrap();
        }
        let mut journal = Journal {
            schema: 1,
            pending: true,
            version: "2026.12.1".into(),
            previous: "2026.11.1".into(),
            deadline_epoch: 0,
            health_confirmed: false,
            ..Default::default()
        };
        let path = layout.state_dir().join("update.json");
        journal.write(&path).unwrap();
        let started = state::start_as(&layout, Some(&id), next_build());
        let s = started.store();
        assert_eq!((s.unavailable(), s.is_open()), (None, true));
        let copy = copy_of(root, next_build());
        let consents = || {
            let read = settings::load(&layout.state_dir()).unwrap().settings;
            read.update_without_copy().len()
        };
        let mut ctx = PassCtx::default();
        housekeeping::pass(&mut ctx);
        assert_eq!(copy.exists(), !accepted);
        assert_eq!(consents(), usize::from(accepted));
        (journal.pending, journal.health_confirmed) = (false, true);
        journal.write(&path).unwrap();
        housekeeping::pass(&mut ctx);
        assert!(!copy.exists());
        assert_eq!(consents(), 0);
        assert_eq!(history(s, "c1").unwrap(), [b"kept".to_vec()]);
    }
}

/// What both releases find under `root` after a kill in the window of `slow_build` (§13.6 (3)): N
/// goes on to its own version; N-1 opens the store, the copy put back over it when there is one
/// (what the guard does at a revert). Returns the version the kill left.
fn each_release_opens(root: &Path, seed: u8, message: &[u8]) -> usize {
    let (n, last) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    copy_node(root, n.path());
    copy_node(root, last.path());
    let s = build(n.path(), seed, slow_build());
    s.migrate_at_start();
    assert_eq!(s.unavailable(), None);
    assert!(history(&s, "c1").unwrap() == [message]);
    assert!(s.take_unclean(), "the power cut before the window");
    let was = schema::MIGRATIONS.len();
    let kept = copy_of(n.path(), slow_build());
    assert_eq!(version_of(&kept, &key_of(seed)), was);

    let left = version_of(&db_path(root), &key_of(seed));
    let copy = copy_of(last.path(), slow_build());
    let stood = copy.exists();
    assert!(stood || left == was, "past its version with no copy");
    if stood {
        std::fs::rename(&copy, db_path(last.path())).unwrap();
        for p in [wal(last.path()), shm(last.path())] {
            let _ = std::fs::remove_file(p);
        }
    }
    let s = store(last.path(), seed);
    assert!(history(&s, "c1").unwrap() == [message]);
    left
}

/// §13.6 (1), (3): at no moment is a store neither N's to migrate nor N-1's to open. The start is
/// killed as soon as each thing it makes is there, and at moments spread over the whole window.
#[test]
fn a_start_killed_at_any_moment_leaves_a_store_that_both_releases_open() {
    let name = "a_start_killed_at_any_moment_leaves_a_store_that_both_releases_open";
    if let Some(root) = std::env::var_os(CHILD) {
        let s = build(Path::new(&root), 12, slow_build());
        s.migrate_at_start();
        // no clean close, whenever the kill comes
        std::mem::forget(s);
        return;
    }
    let message = vec![b'm'; 6 << 20];
    let cut = tempfile::tempdir().unwrap();
    a_cut_store(cut.path(), 12, &message);
    // killed once `at` says so, or left to its end
    let run = |at: &dyn Fn(&Path, Duration) -> bool| {
        let t = tempfile::tempdir().unwrap();
        copy_node(cut.path(), t.path());
        let mut c = child(name, t.path().as_os_str()).spawn().unwrap();
        let begun = Instant::now();
        while c.try_wait().unwrap().is_none() && !at(t.path(), begun.elapsed()) {
            std::thread::sleep(Duration::from_micros(200));
        }
        let _ = c.kill();
        c.wait().unwrap();
        let took = begun.elapsed();
        (each_release_opens(t.path(), 12, &message), took)
    };
    let (end, whole) = run(&|_, _| false);
    assert_eq!(end, slow_build().len());
    let mut left = vec![
        run(&|r, _| unclean_mark(r).exists()).0,
        run(&|r, _| companion(&copy_of(r, slow_build()), ".tmp").exists()).0,
        run(&|r, _| copy_of(r, slow_build()).exists()).0,
    ];
    for i in 1..8 {
        left.push(run(&|_, t| t >= whole * i / 8).0);
    }
    eprintln!("D17: the window {whole:?}; the versions the kills left {left:?}");
    assert!(left.iter().any(|v| *v < slow_build().len()), "{left:?}");

    // and between two steps, exactly
    let t = tempfile::tempdir().unwrap();
    copy_node(cut.path(), t.path());
    build(t.path(), 12, cut_build()).migrate_at_start();
    assert_eq!(
        each_release_opens(t.path(), 12, &message),
        next_build().len()
    );
}

/// §19 figures for row D2 (printed; run alone with `--nocapture` for clean numbers): the open
/// files while open, the WAL one turn writes, the file's size, the open and the close on this
/// box. The asserted bounds are loose regression bounds, not the figures.
#[test]
fn the_figures_of_a_turn() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let s = store(root, 8);
    // a conversation of 20 turns, then the store closed (a clean file, no WAL)
    for _ in 0..20 {
        turn(&s, "c1", &[&[b'q'; 300], &[b'a'; 1500]]);
    }
    idle_passes(&s);
    let file = std::fs::metadata(db_path(root)).unwrap().len();
    // the open (a history read) and one more turn
    let rss_closed = rss_kib();
    let t0 = Instant::now();
    history(&s, "c1").unwrap();
    let open_ms = t0.elapsed().as_secs_f64() * 1e3;
    let rss_open = rss_kib();
    let fds = open_fds_under(root).len();
    let wal_open = std::fs::metadata(wal(root)).map(|m| m.len()).unwrap_or(0);
    turn(&s, "c1", &[&[b'q'; 300], &[b'a'; 1500]]);
    let wal_turn = std::fs::metadata(wal(root)).unwrap().len() - wal_open;
    s.on_pass();
    let t1 = Instant::now();
    s.on_pass();
    let close_ms = t1.elapsed().as_secs_f64() * 1e3;
    assert!(!s.is_open());
    // WAL frames: a 32-byte header, then 24 + 4096 bytes per page written
    let frames = wal_turn.saturating_sub(if wal_open == 0 { 32 } else { 0 }) / (24 + 4096);
    eprintln!(
        "D2 figures: open files while open {fds}; state.db after 20 turns {file} B; \
         one turn's WAL {wal_turn} B ({frames} page frames); open {open_ms:.2} ms; \
         close {close_ms:.2} ms (this box, not an SD card); VmRSS closed {rss_closed} kB, \
         open after a history read {rss_open} kB"
    );
    assert_eq!(fds, 3);
    assert!(wal_turn > 0 && wal_turn < 128 * 1024, "{wal_turn}");
}
