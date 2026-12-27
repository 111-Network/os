//! Layer 8 row L4 (`os/8-storage/README.md` §13.6 (3), (4), §2.5; G13 (5), (8)): the stores and the
//! legacy files go back with the release, through the real guard and the real root helper on scratch
//! roots. The stores are real SQLCipher files migrated with their copy taken (`mesh111`'s
//! `store/copy.rs`), the messages go between two real fabrics, the legacy files are moved by the real
//! import. What `node111` can plant in the directories the guard works in is here too; the guard cut
//! between two steps is tested beside the code (`src/update_guard.rs`).

use mesh111::fabric::{Fabric, FabricSettings};
use mesh111::keys::{KeyProvider, StoreKey, NODE_STATE_KDF_TAG, STORE_KDF_TAG};
use mesh111::link::lossy::{self, EndSpec, LossyConfig};
use mesh111::link::LinkId;
use mesh111::sealer::Sealer;
use mesh111::store::schema::migrate_with;
use mesh111::store::{
    copy_before_migration, open_encrypted, Class, Dir, EpochDecision, MigrationCopy, MsgState,
    OpenParams, Store, StoreError,
};
use node111::daemon::fabric::sealer::{self, IdentitySealer};
use node111::daemon::state::service::{stream_of, Ops};
use node111::daemon::state::{db_path, legacy, schema, Durability, NodeState, StateError};
use node111::daemon::storage::lock;
use node111::daemon::DaemonLayout;
use node111::probation::Journal;
use node111::testkit::MockRunner;
use node111::update_guard::{self, GuardReport, Writes};
use node111::update_helper;
use node111::util::run::Output;
use rusqlite::Connection;
use serde_json::json;
use std::fs;
use std::os::unix::fs::{chown, symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const OLD: &str = "2026.10.01";
const NEW: &str = "2026.10.12";
const DEADLINE: u64 = 1_760_000_600;
/// Any uid that is not root's.
const NODE: u32 = 65534;

fn is_root() -> bool {
    // SAFETY: geteuid(2) cannot fail and touches no memory.
    unsafe { libc::geteuid() == 0 }
}

/// How a release is left behind.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    /// It never got ready: its own guard reverts once the probation has expired (`revert_to`).
    Guard,
    /// It got ready and is unhealthy: the root helper flips, and the next guard is the release before's.
    Helper,
}
const WAYS: [Way; 2] = [Way::Guard, Way::Helper];

/// A node root with two releases, the newer on probation.
struct Node {
    root: tempfile::TempDir,
}

impl Node {
    fn new() -> Node {
        let root = tempfile::tempdir().unwrap();
        for release in [OLD, NEW] {
            fs::create_dir_all(root.path().join("releases").join(release)).unwrap();
        }
        let node = Node { root };
        fs::create_dir(node.at("state")).unwrap();
        node.on_probation();
        node
    }

    fn on_probation(&self) {
        update_helper::flip_current(&self.layout(), NEW).unwrap();
        Journal {
            schema: 1,
            pending: true,
            version: NEW.into(),
            previous: OLD.into(),
            deadline_epoch: DEADLINE,
            health_confirmed: false,
            ..Default::default()
        }
        .write(&self.at("state/update.json"))
        .unwrap();
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        fs::create_dir_all(self.at(rel).parent().unwrap()).unwrap();
        fs::write(self.at(rel), text).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        let read = fs::read(self.at(rel)).ok();
        read.map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    fn layout(&self) -> DaemonLayout {
        DaemonLayout {
            root: self.root.path().to_path_buf(),
            etc: self.at("etc"),
        }
    }

    fn current(&self) -> Option<String> {
        update_helper::current_version(&self.layout())
    }

    /// One start's guard, of the build that writes `writes`.
    fn guard(&self, writes: Writes, now: u64) -> GuardReport {
        update_guard::run_as(&self.layout(), &systemctl("reset-failed"), now, writes)
    }

    /// The node on the release before, whichever way: `new` and `old` are what the two write.
    fn revert(&self, way: Way, new: Writes, old: Writes) {
        match way {
            Way::Guard => {
                let report = self.guard(new, DEADLINE + 1);
                assert_eq!(report.reverted.as_deref(), Some(OLD));
            }
            Way::Helper => {
                self.write(
                    "state/revert-request.json",
                    &format!(r#"{{"schema":1,"version":"{NEW}"}}"#),
                );
                update_helper::run_with(&self.layout(), &systemctl("restart"), DEADLINE).unwrap();
                assert_eq!(self.current().as_deref(), Some(OLD));
                let report = self.guard(old, DEADLINE);
                assert!(report.reverted.is_none(), "the journal is closed");
            }
        }
        assert_eq!(self.current().as_deref(), Some(OLD));
    }

    fn identity(&self) -> node111::identity::Identity {
        let dir = self.at("identity");
        if !dir.exists() {
            return node111::identity::generate(&dir).unwrap();
        }
        node111::identity::load(&dir).unwrap()
    }

    fn key(&self, tag: &'static [u8]) -> StoreKey {
        let keys = sealer::node_state_keys(&self.identity()).unwrap();
        keys.key_for(tag).unwrap()
    }

    fn fabric_db(&self, name: &str) -> Connection {
        open_encrypted(&self.at("fabric").join(name), &self.key(STORE_KDF_TAG)).unwrap()
    }
}

fn systemctl(verb: &str) -> MockRunner {
    let out = Output {
        status: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    MockRunner::new(vec![(format!("systemctl {verb} 111node.service"), out)])
}

/// The names in `dir` that start with `prefix`, sorted.
fn names(dir: &Path, prefix: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with(prefix))
        .collect();
    names.sort();
    names
}

fn user_version(c: &Connection) -> i64 {
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

// ------------------------------------------------------------------ the fabric store

/// This build is the new release here; the one before it wrote this schema.
const BEFORE: usize = 4;

/// What the migration after [`BEFORE`] made, in an order that drops.
const MADE_SINCE: &str = "
DROP TRIGGER custody_totals_insert; DROP TRIGGER custody_totals_delete;
DROP TRIGGER custody_totals_update; DROP INDEX custody_open_by_dest;
DROP INDEX custody_forward_open; DROP INDEX custody_committed;
DROP INDEX custody_forward_open_by_dest; DROP TABLE custody_totals;
PRAGMA user_version = 4;";

/// The store opened as a build of version [`BEFORE`] opens it.
fn open_before(c: &Connection) -> Result<(), StoreError> {
    migrate_with(c, &[""; BEFORE])
}

/// A running fabric on a node's root, with the real identity.
struct Running {
    fabric: Fabric,
    sealer: Arc<IdentitySealer>,
    decision: EpochDecision,
}

impl Running {
    fn start(node: &Node) -> Running {
        let identity = node.identity();
        let (counters, _) = sealer::open_counters(&node.at("identity")).unwrap();
        let sealer = Arc::new(IdentitySealer::new(identity, counters));
        fs::create_dir_all(node.at("fabric")).unwrap();
        sealer.ensure_announce(&node.at("fabric"), &sealer::appdata(0, None));
        let params = OpenParams {
            announce_last: sealer.announce_last(),
            restore_floor_set: false,
        };
        let key = node.key(STORE_KDF_TAG);
        let (store, decision) = Store::open(&node.at("fabric"), &key, &params).unwrap();
        let settings = FabricSettings::default();
        let handle: Arc<dyn Sealer> = sealer.clone();
        let fabric = Fabric::start(handle, store, decision, settings).unwrap();
        Running {
            fabric,
            sealer,
            decision,
        }
    }

    async fn stop(self) {
        self.fabric.shutdown().await.unwrap();
        self.sealer.shutdown_counters().unwrap();
    }

    async fn restarted(self, node: &Node) -> Running {
        self.stop().await;
        Running::start(node)
    }

    fn end(&self, name: &str) -> EndSpec {
        EndSpec {
            id: LinkId::new(name),
            announce: self.sealer.own_announce(),
            events: self.fabric.link_events(),
            cfg: LossyConfig::default(),
        }
    }

    async fn link(&self, to: &Running, name: &str) {
        let (a, b) = lossy::pair(self.end(name), to.end(name));
        self.fabric.add_link(a, None).await.unwrap();
        to.fabric.add_link(b, None).await.unwrap();
    }

    /// Sends `text` and waits until it is acknowledged.
    async fn deliver(&self, to: &Running, text: &str) {
        let id = self.fabric.send(to.sealer.node_id(), text, None).await;
        let id = id.unwrap();
        for _ in 0..1000 {
            if self.fabric.message(id).await.unwrap().state == MsgState::Delivered {
                return;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        panic!("{text:?} was never delivered");
    }

    async fn inbox(&self, from: &Running) -> Vec<String> {
        let thread = self.fabric.thread(from.sealer.node_id(), 100).await;
        let thread = thread.unwrap().messages.into_iter();
        thread
            .filter(|m| m.dir == Dir::In)
            .filter_map(|m| m.text)
            .collect()
    }
}

/// The disk as a power cut leaves it: the files as they are while the node runs.
fn power_cut(node: &Node) -> Node {
    let copy = Node::new();
    let mut dirs = vec![PathBuf::from("fabric"), PathBuf::from("identity")];
    while let Some(dir) = dirs.pop() {
        fs::create_dir_all(copy.root.path().join(&dir)).unwrap();
        for e in fs::read_dir(node.root.path().join(&dir)).unwrap() {
            let e = e.unwrap();
            let rel = dir.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                dirs.push(rel);
            } else {
                fs::copy(e.path(), copy.root.path().join(rel)).unwrap();
            }
        }
    }
    copy
}

/// G13 (8), both ways: the release on probation migrated the fabric store, sent and received, and lost
/// its power with commits in the WAL. The release before finds the store it can read, 0600; the newer
/// one is kept with its commits, and its attachment's files stay. The store put back mints a new epoch
/// at its first open, so the next message is received: under the old epoch it would take the number of
/// one the peer has, and be dropped as delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_ways_back_restore_the_fabric_store_and_the_next_message_is_received() {
    let old = Writes {
        fabric: BEFORE as i64,
        node_state: 0,
    };
    for way in WAYS {
        let (node, peer) = (Node::new(), Node::new());
        let (a, mut b) = (Running::start(&node), Running::start(&peer));
        let (card, peers) = (
            a.fabric.card().await.unwrap(),
            b.fabric.card().await.unwrap(),
        );
        a.fabric.add_contact_card(&peers.text).await.unwrap();
        b.fabric.add_contact_card(&card.text).await.unwrap();
        a.link(&b, "before").await;
        a.deliver(&b, "before the update").await;
        a.stop().await;
        node.fabric_db("store.db")
            .execute_batch(MADE_SINCE)
            .unwrap();

        let a = Running::start(&node);
        assert!(
            matches!(a.decision, EpochDecision::Keep { .. }),
            "{:?}",
            a.decision
        );
        // The far end of the closed link would keep its frames.
        b = b.restarted(&peer).await;
        a.link(&b, "probation").await;
        a.deliver(&b, "on probation").await;
        let blob = a
            .fabric
            .with_store(|s| s.blob_put_private(&[7; 50_000], Class::Human));
        let blob = blob.await.unwrap().unwrap().0;
        let node = power_cut(&node);
        a.stop().await;
        let wal = fs::metadata(node.at("fabric/store.db-wal")).unwrap().len();
        assert!(wal > 0, "commits in the WAL");
        let k = Writes::OURS.fabric;
        assert!(node.at(&format!("fabric/store.db.pre-v{k}")).is_file());

        node.revert(way, Writes::OURS, old);

        let aside = format!("store.db.rolled-back-v{k}");
        let live = fs::metadata(node.at("fabric/store.db")).unwrap();
        assert_eq!(live.mode() & 0o7777, 0o600);
        let there = names(&node.at("fabric"), "store.db");
        assert!(
            there.contains(&aside) && there.contains(&format!("{aside}-wal")),
            "{there:?}"
        );
        assert!(!there.iter().any(|n| n.contains(".pre-v")), "{there:?}");
        let c = node.fabric_db("store.db");
        open_before(&c).expect("the release before reads it");
        drop(c);
        let c = node.fabric_db(&aside);
        assert_eq!(user_version(&c), k);
        assert!(matches!(
            open_before(&c),
            Err(StoreError::SchemaTooNew { .. })
        ));
        let sent = "SELECT count(*) FROM messages";
        let sent: i64 = c.query_row(sent, [], |r| r.get(0)).unwrap();
        assert_eq!(sent, 2, "the message of the probation is kept");
        drop(c);

        let a = Running::start(&node);
        assert!(
            matches!(a.decision, EpochDecision::Mint(r) if r.unclean),
            "{way:?}: {:?}",
            a.decision
        );
        let data = a.fabric.with_store(move |s| s.blob_dir().data_path(&blob));
        let data = data.await.unwrap();
        assert!(data.exists(), "{way:?}: the probation's attachment");
        b = b.restarted(&peer).await;
        a.link(&b, "after").await;
        a.deliver(&b, "after the revert").await;
        assert_eq!(
            b.inbox(&a).await,
            ["before the update", "on probation", "after the revert"],
            "{way:?}"
        );
        a.stop().await;
        b.stop().await;
    }
}

// ------------------------------------------------------------------ the node-state store

/// The rows of the node-state store in the file `name`, by the key of this node.
fn records(node: &Node, name: &str) -> (i64, Vec<String>) {
    let c = open_encrypted(&node.at("node").join(name), &node.key(NODE_STATE_KDF_TAG)).unwrap();
    let mut st = c.prepare("SELECT id FROM records ORDER BY id").unwrap();
    let ids = st.query_map([], |r| r.get(0)).unwrap();
    let ids = ids.map(|r| r.unwrap()).collect();
    (user_version(&c), ids)
}

/// The next release's migration: a table of its own, and a record beside each.
const NEXT: &str = "CREATE TABLE later (x INTEGER) STRICT;
INSERT INTO records (ns, id, seq, boot_id, mono_ms, state, body)
SELECT ns, 'probation', seq + 100, boot_id, mono_ms, state, body FROM records;";

/// G13 (8), both ways, with this very build as the release before: a next one adds a migration to the
/// node-state store and a record; `111 update-guard` of this build ends the root helper's revert.
#[test]
fn both_ways_back_restore_the_node_state_store_this_build_reads() {
    let new = Writes {
        node_state: Writes::OURS.node_state + 1,
        ..Writes::OURS
    };
    let k = new.node_state;
    for way in WAYS {
        let node = Node::new();
        let record = |id: &str| {
            let store = NodeState::new(
                node.root.path(),
                &sealer::node_state_keys(&node.identity()).unwrap(),
            );
            store.write(Durability::Full, |w| {
                Ops::new(w).put("agent/tasks", id, "done", b"{}")
            })
        };
        record("before").unwrap();
        let (db, key) = (db_path(node.root.path()), node.key(NODE_STATE_KDF_TAG));
        let next = [schema::MIGRATIONS, &[NEXT]].concat();
        let c = open_encrypted(&db, &key).unwrap();
        let c = copy_before_migration(c, &db, &key, &next, MigrationCopy::Take).unwrap();
        migrate_with(&c, &next).unwrap();
        drop(c);
        assert!(record("refused").is_err(), "this build cannot read it");

        node.revert(way, new, Writes::OURS);

        assert_eq!(records(&node, "state.db"), (k - 1, vec!["before".into()]));
        let aside = format!("state.db.rolled-back-v{k}");
        let both = vec!["before".into(), "probation".into()];
        assert_eq!(records(&node, &aside), (k, both));
        record("after").unwrap();
        // and nothing moves at the starts after it
        let there = names(&node.at("node"), "state.db");
        assert!(!there.iter().any(|n| n.contains(".pre-v")), "{there:?}");
        for _ in 0..2 {
            update_guard::run_with(&node.layout(), &systemctl("none"), DEADLINE + 1);
        }
        assert_eq!(names(&node.at("node"), "state.db"), there);
        assert_eq!(records(&node, "state.db").1, ["after", "before"]);
    }
}

/// §13.6 (1), (3): what a copy cut short leaves is deleted at the next start, of either release and on
/// probation or not; it is never a store.
#[test]
fn a_copy_cut_short_is_deleted_and_never_put_back() {
    for (way, writes) in [(Way::Guard, 6), (Way::Guard, 5), (Way::Helper, 5)] {
        let node = Node::new();
        node.write("fabric/store.db", "the store");
        node.write("fabric/store.db-wal", "its WAL");
        for suffix in ["", "-wal", "-shm"] {
            node.write(
                &format!("fabric/store.db.pre-v6.tmp{suffix}"),
                "half a copy",
            );
        }
        node.write("fabric/store.db.pre-v6.tmp.mine", "another's");
        let writes = Writes {
            fabric: writes,
            node_state: 1,
        };
        match way {
            Way::Guard => {
                assert!(node.guard(writes, DEADLINE).reverted.is_none());
            }
            Way::Helper => node.revert(way, writes, writes),
        }
        assert_eq!(node.read("fabric/store.db").as_deref(), Some("the store"));
        assert_eq!(
            names(&node.at("fabric"), "store.db"),
            ["store.db", "store.db-wal", "store.db.pre-v6.tmp.mine"]
        );
    }
}

// ------------------------------------------------------------------ the legacy files

/// The turns of the one conversation in the store.
fn turns(store: &NodeState) -> Vec<String> {
    let read = store.read(|c| -> Result<Vec<String>, StateError> {
        let mut st = c.prepare("SELECT CAST(body AS TEXT) FROM entries ORDER BY seq")?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(rows)
    });
    read.unwrap()
}

/// G13 (5), both ways, with no copy of any store: the first release with the node-state store imports
/// the agent's files and adds a turn; reverted, the release before finds every file where it left it.
/// It appends a turn of its own, and the second update takes exactly that one, once.
#[test]
fn both_ways_back_return_the_legacy_files_with_no_copy_of_any_store() {
    let before = Writes {
        node_state: 0,
        ..Writes::OURS
    };
    let turn = |text: &str| json!({"role": "user", "content": text}).to_string();
    let conversation = "agent/conversations/c-1.jsonl";
    let decision = json!({"schema": 1, "decision": "accepted", "at": "2026-12-01T00:00:00Z",
        "applied": {"message_id": "m"}});
    let proposal = |id: &str| {
        json!({"schema": 1, "id": id, "node_id": null, "task_id": null, "kind": "chat",
            "title": id, "body": "x", "created_at": "2026-12-01T00:00:00Z"})
        .to_string()
    };
    let task = json!({"schema": 1, "id": "t-1", "kind": "diagnose", "refs": [], "note": null,
        "state": "done"});
    let ring = json!({"ns": "heal/incidents", "id": "i-1", "state": "closed", "body": {}});
    let files = [
        (conversation, format!("{}\n{}\n", turn("one"), turn("two"))),
        ("agent/decisions/p-1.json", decision.to_string()),
        ("agent/proposals/p-1.json", proposal("p-1")),
        ("agent/proposals/p-open.json", proposal("p-open")),
        ("agent/tasks/t-1.json", task.to_string()),
        (legacy::RING, format!("{ring}\n")),
    ];
    for way in WAYS {
        let node = Node::new();
        let root = node.root.path();
        for (rel, text) in &files {
            node.write(rel, text);
        }
        let keys = sealer::node_state_keys(&node.identity()).unwrap();
        let store = Arc::new(NodeState::new(root, &keys));
        legacy::import(root, &store);
        for (rel, _) in &files {
            assert!(!node.at(rel).exists(), "{rel} is imported");
        }
        let stream = stream_of("agent/conversations", "c-1");
        store
            .write(Durability::Normal, |w| {
                Ops::new(w).append(&stream, turn("on probation").as_bytes())
            })
            .unwrap();
        assert!(names(&node.at("node"), "state.db.").is_empty(), "no copy");

        node.revert(way, Writes::OURS, before);

        for (rel, text) in &files {
            assert_eq!(node.read(rel).as_ref(), Some(text), "{way:?}: {rel}");
        }
        assert!(!node.at(legacy::LEGACY_DIR).exists());
        assert!(!node.at(legacy::RING_LEGACY).exists());

        // N-1 goes on with its files, then the second update
        let text = node.read(conversation).unwrap();
        node.write(conversation, &format!("{text}{}\n", turn("reverted")));
        legacy::import(root, &store);
        let want = ["one", "two", "on probation", "reverted"].map(turn);
        assert_eq!(turns(&store), want, "{way:?}");
        assert!(node.at("agent/legacy-v0/conversations/c-1.jsonl").exists());
        // a build that reads the node-state store leaves them there
        update_guard::run_with(&node.layout(), &systemctl("none"), DEADLINE);
        assert!(node.at("agent/legacy-v0/conversations/c-1.jsonl").exists());
    }
}

/// A place that is taken keeps its file, and so does the kept one; a proposal goes back only with its
/// decision, without which the release before would show it open.
#[test]
fn a_legacy_file_never_goes_over_another_and_a_proposal_waits_for_its_decision() {
    let node = Node::new();
    let kept = |rel: &str| format!("agent/legacy-v0/{rel}");
    for rel in [
        "decisions/p1.json",
        "proposals/p1.json",
        "proposals/p2.json",
        "tasks/t.json",
    ] {
        node.write(&kept(rel), "kept");
    }
    node.write("agent/tasks/t.json", "newer");
    fs::remove_file(node.at(&kept("decisions/p1.json"))).unwrap();
    fs::create_dir(node.at(&kept("decisions/p1.json"))).unwrap(); // does not move
    node.write("state/heal/journal.jsonl", "newer");
    node.write("state/heal/legacy-v0.jsonl", "kept");
    let before = Writes {
        fabric: 5,
        node_state: 0,
    };
    for _ in 0..2 {
        node.revert(Way::Helper, before, before);
        for (rel, want) in [
            ("agent/tasks/t.json", Some("newer")),
            (&*kept("tasks/t.json"), Some("kept")),
            ("agent/proposals/p1.json", None),
            (&*kept("proposals/p1.json"), Some("kept")),
            ("agent/proposals/p2.json", Some("kept")),
            ("state/heal/journal.jsonl", Some("newer")),
            ("state/heal/legacy-v0.jsonl", Some("kept")),
        ] {
            assert_eq!(node.read(rel).as_deref(), want, "{rel}");
        }
        node.on_probation();
    }
}

// ------------------------------------------------------------------ when nothing may move

/// What a release on probation leaves, as plain files: the guard never opens a store.
fn plain() -> Node {
    let node = Node::new();
    for (rel, text) in PLAIN {
        node.write(rel, text);
    }
    node
}
const PLAIN: [(&str, &str); 9] = [
    ("fabric/store.db", "the new store"),
    ("fabric/store.db-wal", "its WAL"),
    ("fabric/store.db.pre-v6", "the old store"),
    ("node/state.db", "the new state"),
    ("node/state.db.pre-v2", "the old state"),
    ("agent/legacy-v0/decisions/p1.json", "a decision"),
    ("agent/legacy-v0/proposals/p1.json", "a proposal"),
    ("agent/legacy-v0/conversations/c1.jsonl", "a conversation"),
    ("state/heal/legacy-v0.jsonl", "the ring"),
];
const N: Writes = Writes {
    fabric: 6,
    node_state: 2,
};
const N_BEFORE: Writes = Writes {
    fabric: 5,
    node_state: 0,
};

fn untouched(node: &Node, what: &str) {
    for (rel, text) in PLAIN {
        assert_eq!(node.read(rel).as_deref(), Some(text), "{what}: {rel}");
    }
}

/// §13.2: while a store verb holds `node/lock` the unit starts again and again, a guard before each
/// start. Nothing moves under the verb, the flip is made, and the guard that finds the lock free ends it.
#[test]
fn nothing_moves_while_a_store_verb_holds_the_lock() {
    let node = plain();
    let verb = lock::acquire(node.root.path()).unwrap();
    node.revert(Way::Guard, N, N_BEFORE);
    untouched(&node, "the revert");
    node.guard(N_BEFORE, DEADLINE);
    untouched(&node, "the start after it");
    drop(verb);
    node.guard(N_BEFORE, DEADLINE);
    let live = node.read("fabric/store.db");
    assert_eq!(live.as_deref(), Some("the old store"));
    assert!(node.at("agent/proposals/p1.json").exists());
    let lock = fs::metadata(node.at("node/lock")).unwrap();
    assert_eq!(lock.permissions().mode() & 0o777, 0o600);
}

/// The guard never makes `node/lock`: the daemon could not open root's.
#[test]
fn a_missing_lock_is_not_made() {
    let node = plain();
    node.revert(Way::Guard, N, N_BEFORE);
    assert!(!node.at("node/lock").exists());
    assert_eq!(node.read("node/state.db").as_deref(), Some("the old state"));
}

/// A revert that cannot be made moves nothing, however often the unit starts: under the release that
/// stays each start would put an older store in. Nor does a damaged release that gives way to a newer.
#[test]
fn a_release_that_stays_or_gives_way_to_a_newer_one_keeps_its_stores() {
    let node = plain();
    fs::remove_dir(node.at("releases").join(OLD)).unwrap();
    for _ in 0..3 {
        assert!(node.guard(N, DEADLINE + 1).reverted.is_none());
        untouched(&node, "no release to go back to");
    }

    let node = plain();
    fs::remove_file(node.at("state/update.json")).unwrap();
    update_helper::flip_current(&node.layout(), OLD).unwrap();
    let sum = node111::util::hash::sha256_bytes(b"111");
    for (release, text) in [(OLD, "damaged"), (NEW, "111")] {
        node.write(&format!("releases/{release}/bin/111"), text);
        let list = format!("releases/{release}/share/payload.manifest");
        node.write(&list, &format!("{sum}  bin/111\n"));
    }
    let report = node.guard(N, DEADLINE);
    assert!(report.torn_payload);
    assert_eq!(report.reverted.as_deref(), Some(NEW));
    untouched(&node, "to a newer release");
}

// ------------------------------------------------------------------ what node111 can plant

/// Everything under `dir`: path, owner, group, mode, and a file's bytes or a link's target.
fn listing(dir: &Path) -> Vec<(PathBuf, u32, u32, u32, Vec<u8>)> {
    let mut all = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            let m = fs::symlink_metadata(&path).unwrap();
            let bytes = match m.file_type() {
                t if t.is_dir() => {
                    dirs.push(path.clone());
                    Vec::new()
                }
                t if t.is_file() => fs::read(&path).unwrap(),
                _ => Vec::new(),
            };
            all.push((path, m.uid(), m.gid(), m.mode(), bytes));
        }
    }
    all.sort();
    all
}

/// Root's files outside the node: names the guard looks for, in directories a link can lead it to.
fn outside() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    for (rel, text) in PLAIN {
        fs::create_dir_all(t.path().join(rel).parent().unwrap()).unwrap();
        fs::write(t.path().join(rel), format!("outside: {text}")).unwrap();
    }
    fs::create_dir(t.path().join("empty")).unwrap();
    t
}

/// [`plain`], what `node111` owns on a real node given to another uid (as root).
fn given() -> Node {
    let node = plain();
    node.write("node/lock", "");
    if is_root() {
        for top in ["fabric", "node", "agent", "state/heal"] {
            node111::install::layout::give(&node.at(top), (NODE, NODE)).unwrap();
        }
    }
    node
}

fn mkfifo(path: &Path) {
    let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
}

/// Whatever stands at `path`, gone.
fn clear(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path).unwrap(),
        Ok(_) => fs::remove_file(path).unwrap(),
        Err(_) => fs::create_dir_all(path.parent().unwrap()).unwrap(),
    }
}

/// A link, a second name of root's file, a FIFO, a directory or an empty file at every name the guard
/// opens, moves or makes, on both ways back: the guard ends, the release is reverted, nothing outside
/// the node is touched, no file of root's changes its owner or mode, and what was not planted on goes
/// back. A second start changes nothing outside either.
#[test]
fn nothing_planted_leads_the_guard_out_of_the_node_or_stops_the_revert() {
    type Plant = fn(&Path, &Path);
    let plants: [(&str, Plant); 6] = [
        ("a link", |at, out| symlink(out, at).unwrap()),
        ("a dangling link", |at, _| {
            symlink("/nowhere/x", at).unwrap()
        }),
        ("a second name", |at, out| {
            let file = if out.is_dir() {
                out.join("f")
            } else {
                out.to_path_buf()
            };
            if out.is_dir() {
                fs::write(&file, "outside").unwrap();
            }
            fs::hard_link(file, at).unwrap();
        }),
        ("a FIFO", |at, _| mkfifo(at)),
        ("a directory", |at, _| {
            fs::create_dir_all(at.join("x")).unwrap()
        }),
        ("nothing in it", |at, _| fs::write(at, "").unwrap()),
    ];
    let names = [
        "fabric",
        "fabric/store.db",
        "fabric/store.db-wal",
        "fabric/store.db-shm",
        "fabric/store.db.pre-v6",
        "fabric/store.db.pre-v6.tmp",
        "fabric/store.db.pre-v6-wal",
        "fabric/store.db.rolled-back-v6",
        "fabric/store.db.rolled-back-v6-wal",
        "node",
        "node/lock",
        "agent",
        "agent/decisions",
        "agent/.decisions.guard",
        "agent/decisions/p1.json",
        "agent/proposals",
        "agent/legacy-v0",
        "agent/legacy-v0/decisions",
        "agent/legacy-v0/decisions/p1.json",
        "agent/legacy-v0/proposals/p1.json",
        "agent/legacy-v0/conversations",
        "state/heal",
        "state/heal/journal.jsonl",
        "state/heal/legacy-v0.jsonl",
    ];
    for way in WAYS {
        for name in names {
            for (kind, plant) in plants {
                let what = format!("{way:?}: {kind} at {name}");
                let (node, out) = (given(), outside());
                let target = match out.path().join(name) {
                    there if there.exists() => there,
                    _ => out.path().join("empty"),
                };
                clear(&node.at(name));
                plant(&node.at(name), &target);
                let before = listing(out.path());

                node.revert(way, N, N_BEFORE);
                assert!(listing(out.path()) == before, "{what}: outside the node");
                node.guard(N_BEFORE, DEADLINE + 1);
                assert!(
                    listing(out.path()) == before,
                    "{what}: outside, the next start"
                );

                // The lock guards everything, so what is planted there keeps everything.
                if name == "node/lock" && !matches!(kind, "nothing in it" | "a second name") {
                    untouched(&node, &what);
                    continue;
                }
                for (rel, text) in [
                    ("fabric/store.db", "the old store"),
                    ("node/state.db", "the old state"),
                    ("agent/conversations/c1.jsonl", "a conversation"),
                    ("state/heal/journal.jsonl", "the ring"),
                ] {
                    let top = |p: &str| p.split('/').next().unwrap().to_string();
                    if top(rel) != top(name) && name != "node" {
                        assert_eq!(node.read(rel).as_deref(), Some(text), "{what}: {rel}");
                    }
                }
                // A copy goes in only as a whole file of its own.
                if name == "fabric/store.db.pre-v6" {
                    let live = node.read("fabric/store.db");
                    assert_eq!(live.as_deref(), Some("the new store"), "{what}");
                }
                // A proposal never stands open without the decision the release before looks for.
                if fs::symlink_metadata(node.at("agent/proposals/p1.json")).is_ok()
                    && !name.ends_with("proposals")
                {
                    let decision = fs::symlink_metadata(node.at("agent/decisions/p1.json"));
                    let taken = name == "agent/legacy-v0/decisions";
                    assert!(decision.is_ok() || taken, "{what}: open");
                }
            }
        }
    }
}

/// `node111` runs beside the guard and swaps the names under it: root's file never becomes `node111`'s,
/// and nothing is made or moved outside the node.
#[test]
fn a_race_under_the_guard_gives_nothing_of_roots_away() {
    let out = outside();
    let (root_file, root_dir) = (out.path().join("fabric/store.db"), out.path().join("empty"));
    let before = listing(out.path());
    let node = given();
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let (copy, sub) = (
                node.at("fabric/store.db.pre-v6"),
                node.at("agent/decisions"),
            );
            let mut n = 0u32;
            while !done.load(Ordering::Relaxed) {
                n += 1;
                let (tmp, dir) = (node.at("fabric/tmp"), node.at("agent/tmp"));
                let _ = fs::remove_file(&tmp);
                match n % 3 {
                    0 => fs::hard_link(&root_file, &tmp).unwrap(),
                    1 => symlink(&root_file, &tmp).unwrap(),
                    _ => fs::write(&tmp, "a copy").unwrap(),
                }
                fs::rename(&tmp, &copy).unwrap();
                let _ = fs::write(node.at("agent/legacy-v0/decisions/p1.json"), "a decision");
                let _ = fs::remove_dir_all(&sub);
                let _ = fs::remove_file(&sub);
                if n % 2 == 0 {
                    symlink(&root_dir, &dir).unwrap();
                } else {
                    fs::create_dir(&dir).unwrap();
                }
                let _ = fs::rename(&dir, &sub);
                let _ = fs::remove_file(&dir);
                let _ = fs::remove_dir(&dir);
            }
        });
        let end = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < end {
            node.guard(N_BEFORE, DEADLINE);
            for name in names(&node.at("fabric"), "store.db.rolled-back") {
                let _ = fs::remove_file(node.at("fabric").join(name));
            }
        }
        done.store(true, Ordering::Relaxed);
    });
    assert!(listing(out.path()) == before, "outside the node");
}

/// §13.6 (3): a store put back is the node user's and 0600, and so is a directory made on the way. A copy
/// of another user's is no copy the daemon took: it stays where it is, and is given to nobody. (As root.)
#[test]
fn a_store_put_back_is_the_node_users_and_0600() {
    if !is_root() {
        eprintln!("skipped: chown needs root");
        return;
    }
    let node = given();
    let copy = |rel: &str| node.at(rel);
    let open = fs::Permissions::from_mode(0o644);
    fs::set_permissions(copy("fabric/store.db.pre-v6"), open).unwrap();
    chown(copy("node/state.db.pre-v2"), Some(0), Some(0)).unwrap();
    node.revert(Way::Guard, N, N_BEFORE);
    for (rel, mode) in [("fabric/store.db", 0o600), ("agent/decisions", 0o700)] {
        let m = fs::metadata(node.at(rel)).unwrap();
        let got = (m.uid(), m.gid(), m.mode() & 0o7777);
        assert_eq!(got, (NODE, NODE, mode), "{rel}");
    }
    assert_eq!(
        node.read("fabric/store.db").as_deref(),
        Some("the old store")
    );
    assert_eq!(node.read("node/state.db").as_deref(), Some("the new state"));
    assert_eq!(fs::metadata(copy("node/state.db.pre-v2")).unwrap().uid(), 0);
}
