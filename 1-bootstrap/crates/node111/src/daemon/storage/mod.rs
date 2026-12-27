//! Layer 8 (§4, §13, §15, §16.1 to §16.3): the node's storage state. Filled by row D14 (`GET
//! /api/v1/storage`'s status, the settings in force and the `storage` frame); row D21 adds the
//! `update_refused_space` notice.
//!
//! One node budget and the stores' housekeeping: `state/storage.json` (D9), the budget on the pass
//! (D10), the `agent` class's reclaimer (D11), the child log rings (D12), the on-request walks
//! (D13), `node/lock` (D16), the migration window's clean-up (D17), the integrity checks (D18),
//! Layer 8's consent copy (D19) and the set-aside store files (D20).
//!
//! **The status** ([`Storage::read`], §16.2) is computed on request and writes nothing: the four
//! budgeted classes from what the pass holds, the others from the walks (D13) and the registry. A
//! read before the store's totals are known opens it (§2.2 rule 7). A figure nothing on this node
//! can tell reads 0 with a null `cap`: `keep` while the settings cannot be read, `disk` while
//! `statvfs` fails.
//!
//! **The frame** ([`on_pass_end`], §4.3 step 8; [`publish_now`]) is sent only on a change §16.3
//! lists ([`Watched`]), against what was last sent, or what held at the start. It carries what the
//! pass holds: the four budgeted classes, no walk, no index, no registry. One exception: a frame due
//! while the totals are unknown opens the store for them first, so it never shows a class empty that
//! is not. A pass compares from memory first and asks the budget for its figures, one `stat` per
//! capped log, only when something moved or the node-state store is open, which a reclaim leaves it.
//!
//! **Never adds** (§1 rule 2): a timer, a task, a frame on an unchanged pass, a walk or an index
//! read on the pass, a write on a GET.
#![allow(dead_code)]

pub mod budget;
pub mod consent;
pub mod integrity;
pub mod lock;
pub mod logs;
pub mod migrate;
pub mod reclaim;
pub mod setaside;
pub mod settings;
pub mod walk;

use crate::daemon::components::manifest::Component;
use crate::daemon::dashboard::api_v1::ApiState;
use crate::daemon::fabric::{self as l5, FabricHandle};
use crate::daemon::housekeeping::PassCtx;
use crate::daemon::services::probe::Provider;
use crate::daemon::services::FabricFacts;
use crate::daemon::state::service::{Class, ServiceError, StateService};
use crate::daemon::state::{self, spool, NodeState};
use budget::{Budget, Rule};
use mesh111::fabric::{Fabric, FabricError};
use mesh111::store::DiskSpace;
use serde::Serialize;
use serde_json::Value;
use settings::{StorageSettings, StorageStore, UpdateError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use walk::{Beside, Walks};

// ---------------------------------------------------------------- the shapes (§16.2)

/// `StorageStatus.schema`.
pub const SCHEMA: u32 = 1;

/// §4.1's closed set in its order, the contract's `StorageClassId`: each class's id, its layer and
/// whether `keep` covers it. The budgeted ones come first, in the order of
/// [`budget::Figures::classes`].
pub const CLASSES: [(&str, u8, bool); 9] = [
    ("fabric", 5, true),
    ("agent", 3, true),
    ("heal", 9, true),
    ("logs", 1, true),
    ("datasets", 8, false),
    ("updates", 1, false),
    ("components", 6, false),
    ("bridge", 6, false),
    ("kb", 0, false),
];

/// `GET /api/v1/storage`'s answer, and the `storage` frame's (`SseStorage`) without `settings` and
/// with the budgeted classes only.
#[derive(Debug, Clone, Serialize)]
pub struct StorageStatus {
    pub schema: u32,
    pub disk: Disk,
    pub keep: Keep,
    pub node_state: state::Status,
    pub integrity: Integrity,
    pub classes: Vec<ClassStatus>,
    pub notices: Vec<Notice>,
    /// The contract's `StorageSettings`, the route's to write; absent on a frame, and while the
    /// file cannot be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
}

/// One filesystem's figures; all 0 when `statvfs` failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Space {
    pub free: u64,
    pub total: u64,
    /// The fabric's built 1 % (§4.2 item 5).
    pub floor: u64,
    pub disk_low: bool,
}

impl Space {
    fn of(disk: Option<DiskSpace>) -> Space {
        let d = disk.unwrap_or(DiskSpace { free: 0, total: 0 });
        Space {
            free: d.free,
            total: d.total,
            floor: d.floor(),
            disk_low: d.below_floor(),
        }
    }
}

/// `StorageDisk`: the root's filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Disk {
    #[serde(flatten)]
    pub root: Space,
    /// `state/origin/` when it is another filesystem (§5.1).
    pub origin: Option<Space>,
}

/// `StorageKeep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Keep {
    pub bytes: u64,
    pub default: u64,
    /// The sum of the caps in force (§4.2 item 3).
    pub effective: u64,
    pub rule: Rule,
}

/// One store's check after an unclean shutdown (§13.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    Checking,
    Ok,
    Failed,
}

/// `StorageIntegrity`; `None`: no check is due.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Integrity {
    pub fabric: Option<Check>,
    pub node_state: Option<Check>,
}

/// `StorageClass`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClassStatus {
    pub id: &'static str,
    pub layer: u8,
    pub bytes: u64,
    pub cap: Option<u64>,
    pub budgeted: bool,
    pub export_offer_needed: bool,
    pub full: bool,
    /// Present when a walk stopped at its bound: `bytes` is a lower bound.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub at_least: bool,
    /// On `agent` in the answer: what stands beside the class, never in `bytes`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beside: Option<Beside>,
}

/// `StorageNotice`: one thing the page shows beside the figures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Notice {
    /// §2.4 rule 4, the spool's count (row D6): always there, 0 included (§16.2's example).
    UnreadableAgentFiles { count: u64 },
    /// §13.6 (5) (row D21).
    UpdateRefusedSpace {
        release: String,
        store: StorageStore,
        needed_bytes: u64,
    },
    /// A `.rolled-back-v<N>`, `.damaged-<n>` or `.replaced-<n>` file's name (row D20).
    SetAsideStore { file: String, bytes: u64 },
}

// ---------------------------------------------------------------- the daemon's storage state

/// What §16.3 lists; a frame is sent when this is no longer what was last sent.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Watched {
    disk_low: bool,
    store_full: bool,
    /// `full` of the classes that can be ([`Class::ALL`]).
    full: [bool; 2],
    /// Why the node-state store is unavailable. Its opens and closes are not here.
    unavailable: Option<String>,
    integrity: Integrity,
    reclaims: u64,
}

/// The node's storage state behind the routes and the frame: one per daemon ([`start`]).
pub struct Storage {
    api: Weak<ApiState>,
    root: PathBuf,
    budget: Arc<Budget>,
    service: StateService,
    fabric: Provider<FabricFacts>,
    /// The fabric's export offer was answered: its store's flag, read at the start.
    fabric_offered: Arc<AtomicBool>,
    /// Held while a frame is made, so of two publishers none sends what the other already sent, or an
    /// older state after it.
    sent: Mutex<Option<Watched>>,
}

/// The daemon's storage state, which the pass's last step publishes from.
static CURRENT: Mutex<Option<Arc<Storage>>> = Mutex::new(None);
/// The stores' checks. A store opens, and may owe one, before [`start`].
static INTEGRITY: Mutex<Integrity> = Mutex::new(Integrity {
    fabric: None,
    node_state: None,
});

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Once, after the budget's start and before the first pass: the state the routes read from `api`,
/// with what holds now as the state already sent, so the first pass publishes only what it changed.
pub async fn start(
    api: &Arc<ApiState>,
    root: &Path,
    budget: Arc<Budget>,
    store: &Arc<NodeState>,
    fabric: &Arc<FabricHandle>,
) -> Arc<Storage> {
    let offered = match fabric.fabric() {
        Some(f) => f.with_store(|s| s.export_offered().unwrap_or(false)).await,
        None => Ok(false),
    };
    let storage = Arc::new(Storage {
        api: Arc::downgrade(api),
        root: root.to_path_buf(),
        service: StateService::of(Arc::clone(store)),
        fabric: fabric.provider(),
        fabric_offered: Arc::new(AtomicBool::new(offered.unwrap_or(false))),
        sent: Mutex::default(),
        budget,
    });
    *lock(&storage.sent) = Some(storage.watched_in(&storage.figures()));
    api.insert_ext(Arc::clone(&storage));
    *lock(&CURRENT) = Some(Arc::clone(&storage));
    storage
}

/// §4.3 step 8: one `storage` frame when something §16.3 lists changed since the last one; nothing
/// before [`start`].
pub fn on_pass_end(ctx: &PassCtx) {
    let current = lock(&CURRENT).clone();
    if let Some(storage) = current {
        storage.publish_changes(Some(ctx));
    }
}

/// `store`'s check reads `check` from now on (§13.7, row D18), published at once. Never from inside
/// one of the node-state store's operations: the frame may open the store.
pub fn publish_now(store: StorageStore, check: Check) {
    {
        let mut i = lock(&INTEGRITY);
        match store {
            StorageStore::Fabric => i.fabric = Some(check),
            StorageStore::NodeState => i.node_state = Some(check),
        }
    }
    let current = lock(&CURRENT).clone();
    if let Some(storage) = current {
        storage.publish_changes(None);
    }
}

impl Storage {
    /// `GET /api/v1/storage` (§16.2), all but `settings`: `declared` is the registry's components.
    /// Blocks on the store's open and on up to six bounded walks: off the async runtime.
    pub fn read(&self, declared: &[Component]) -> StorageStatus {
        let walked = Walks::of(&self.root).figures(declared);
        // an unavailable store says so in `node_state`
        let _ = self.service.usage();
        let figures = self.figures();
        let disk = l5::disk_space(&self.root).or(figures.disk);
        let mut status = self.status(&figures, disk);
        for c in &mut status.classes {
            if c.id == Class::Agent.id() {
                c.beside = Some(walked.beside);
            }
        }
        let budgeted = status.classes.len();
        status
            .classes
            .extend(CLASSES[budgeted..].iter().map(|&(id, layer, budgeted)| {
                let (bytes, at_least) = match id {
                    "updates" => (walked.updates.bytes, walked.updates.at_least),
                    "components" => (walked.components, false),
                    "bridge" => (walked.bridge.bytes, walked.bridge.at_least),
                    "kb" => (walked.kb.bytes, walked.kb.at_least),
                    // `datasets`: the holdings index's, once there is one (row D25)
                    _ => (0, false),
                };
                ClassStatus {
                    id,
                    layer,
                    bytes,
                    cap: None,
                    budgeted,
                    export_offer_needed: false,
                    full: false,
                    at_least,
                    beside: None,
                }
            }));
        status
    }

    /// The settings in force ([`Budget::settings`]), and `keep_default` as the budget holds it;
    /// `None` while the file cannot be read.
    pub fn settings(&self) -> Option<(StorageSettings, u64)> {
        let settings = self.budget.settings()?;
        let default = self.keep_default(&settings);
        Some((settings, default))
    }

    /// Change the settings through [`Budget::update`] and answer those in force after it: the way in
    /// for every writer of `state/storage.json` in the daemon (rows D21 and D26 too). Blocks on the
    /// file: off the async runtime.
    pub fn update<E>(
        &self,
        change: impl FnOnce(&mut StorageSettings) -> Result<(), E>,
    ) -> Result<(StorageSettings, u64), UpdateError<E>> {
        let (after, wrote) = self.budget.update(change)?;
        let now = if wrote {
            after
        } else {
            // what is in force stays, also when that is nothing
            self.budget.settings().unwrap_or(after)
        };
        let default = self.keep_default(&now);
        Ok((now, default))
    }

    /// A human answered the fabric's export offer (§4.5, §13.3): its next pass may prune history.
    pub async fn answer_fabric_offer(&self, fabric: &Fabric) -> Result<(), FabricError> {
        let offered = Arc::clone(&self.fabric_offered);
        let written = fabric.with_store(move |s| {
            s.set_export_offered(true)?;
            offered.store(true, SeqCst);
            Ok(())
        });
        written.await?.map_err(FabricError::Store)
    }

    /// A human answered `class`'s export offer (§4.5). Blocks on the store: off the async runtime.
    pub fn answer_offer(&self, class: Class) -> Result<(), ServiceError> {
        self.budget.answer_offer(class)
    }

    fn keep_default(&self, s: &StorageSettings) -> u64 {
        s.keep_default()
            .or_else(|| self.figures().keep.map(|k| k.default))
            .unwrap_or(0)
    }

    /// The budget's figures, taken now: one `stat` per capped log.
    fn figures(&self) -> budget::Figures {
        #[cfg(test)]
        tests::TAKEN.fetch_add(1, SeqCst);
        self.budget.figures()
    }

    /// The last pass's figure; before the first one, `statvfs` now.
    fn disk(&self, figures: &budget::Figures) -> Option<DiskSpace> {
        figures.disk.or_else(|| l5::disk_space(&self.root))
    }

    /// [`Watched`] with these two; the rest is in memory.
    fn watched(&self, disk_low: bool, reclaims: u64) -> Watched {
        Watched {
            disk_low,
            store_full: self.store_full(),
            full: Class::ALL.map(|c| self.service.is_full(c)),
            unavailable: self.service.store().unavailable().map(|r| r.to_string()),
            integrity: *lock(&INTEGRITY),
            reclaims,
        }
    }

    fn watched_in(&self, figures: &budget::Figures) -> Watched {
        let disk = self.disk(figures);
        self.watched(disk.is_some_and(|d| d.below_floor()), figures.reclaims)
    }

    fn store_full(&self) -> bool {
        (self.fabric)().is_some_and(|f| f.store_full)
    }

    /// One frame when [`Watched`] moved; `pass` at a pass's end, which on an idle node ends here
    /// without the budget's figures.
    fn publish_changes(&self, pass: Option<&PassCtx>) {
        let Some(api) = self.api.upgrade() else {
            return;
        };
        let mut sent = lock(&self.sent);
        if let Some(ctx) = pass {
            // a reclaim leaves the store open until the next pass (§2.2 rule 7): with it closed this
            // one made none
            let same = |w: &Watched| *w == self.watched(ctx.disk_low, w.reclaims);
            if !self.service.store().is_open() && sent.as_ref().is_some_and(same) {
                return;
            }
        }
        let mut figures = self.figures();
        let mut now = self.watched_in(&figures);
        if sent.as_ref() == Some(&now) {
            return;
        }
        if now.unavailable.is_none() && self.service.store().totals().is_none() {
            let _ = self.service.usage();
            figures = self.figures();
            now = self.watched_in(&figures);
        }
        match serde_json::to_value(self.status(&figures, self.disk(&figures))) {
            Ok(frame) => {
                api.events.publish("storage", &frame);
            }
            Err(e) => eprintln!("111 storage: the status is not sent: {e}"),
        }
        *sent = Some(now);
    }

    /// What the pass holds, the frame's body: no walk, no index, no registry.
    fn status(&self, figures: &budget::Figures, disk: Option<DiskSpace>) -> StorageStatus {
        // the exact flag (`PruneReport::export_offer_needed`) is not kept by the fabric's pass: this
        // one also holds while the store is full of what no step removes
        let fabric_offer = self.store_full() && !self.fabric_offered.load(SeqCst);
        let classes = figures.classes.iter().zip(&CLASSES);
        StorageStatus {
            schema: SCHEMA,
            disk: Disk {
                root: Space::of(disk),
                origin: budget::origin_disk(&self.root)
                    .unwrap_or_default()
                    .map(|d| Space::of(Some(d))),
            },
            keep: figures.keep.map_or(
                Keep {
                    bytes: 0,
                    default: 0,
                    effective: 0,
                    rule: Rule::Linux,
                },
                |k| Keep {
                    bytes: k.bytes,
                    default: k.default,
                    effective: k.effective,
                    rule: k.rule,
                },
            ),
            node_state: self.service.store().status(),
            integrity: *lock(&INTEGRITY),
            classes: classes
                .map(|(c, &(id, layer, budgeted))| ClassStatus {
                    id,
                    layer,
                    bytes: c.bytes,
                    cap: c.cap,
                    budgeted,
                    export_offer_needed: c.export_offer_needed || (id == "fabric" && fabric_offer),
                    full: c.full,
                    at_least: false,
                    beside: None,
                })
                .collect(),
            notices: vec![Notice::UnreadableAgentFiles {
                count: spool::unreadable(&self.root),
            }],
            settings: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::dashboard::api_v1::ApiConfig;
    use crate::daemon::dashboard::DashboardState;
    use crate::daemon::fabric::settings::Persisted;
    use crate::daemon::fabric::FabricConfig;
    use crate::daemon::DaemonLayout;
    use mesh111::keys::ModeS;
    use serde_json::json;
    use std::process::Command;
    use std::sync::atomic::AtomicU32;
    use std::sync::RwLock;
    use zeroize::Zeroizing;

    /// The calls of [`Storage::figures`].
    pub(super) static TAKEN: AtomicU32 = AtomicU32::new(0);
    /// Set in the process [`an_idle_pass_takes_no_figures`] runs itself in.
    const ALONE: &str = "NODE111_TEST_IDLE_PASS";

    /// The contract's `StorageClassId` enum; `None` without the checkout (a source tarball of the
    /// crate alone).
    fn contract_class_ids() -> Option<Vec<String>> {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../4-interface/api/openapi.yaml");
        let text = std::fs::read_to_string(path).ok()?;
        let line = text
            .lines()
            .find(|l| l.trim_start().starts_with("StorageClassId:"))?;
        let list = line.split("enum: [").nth(1)?.split(']').next()?;
        Some(list.split(',').map(|k| k.trim().to_string()).collect())
    }

    #[test]
    fn the_class_ids_mirror_the_contract() {
        if let Some(contract) = contract_class_ids() {
            assert_eq!(contract, CLASSES.map(|(id, ..)| id));
        }
        assert_eq!(
            CLASSES.map(|(_, _, budgeted)| budgeted),
            [true, true, true, true, false, false, false, false, false],
            "the budgeted ones first, as the figures list them"
        );
    }

    #[test]
    fn the_shapes_write_the_contracts_keys() {
        let notices = [
            Notice::UnreadableAgentFiles { count: 2 },
            Notice::UpdateRefusedSpace {
                release: "2026.12.1".into(),
                store: StorageStore::NodeState,
                needed_bytes: 9,
            },
            Notice::SetAsideStore {
                file: "store.db.damaged-1".into(),
                bytes: 4,
            },
        ];
        assert_eq!(
            serde_json::to_value(notices).unwrap(),
            json!([
                {"kind": "unreadable_agent_files", "count": 2},
                {"kind": "update_refused_space", "release": "2026.12.1", "store": "node_state",
                 "needed_bytes": 9},
                {"kind": "set_aside_store", "file": "store.db.damaged-1", "bytes": 4},
            ])
        );
        let mut class = ClassStatus {
            id: "bridge",
            layer: 6,
            bytes: 3,
            cap: None,
            budgeted: false,
            export_offer_needed: false,
            full: false,
            at_least: true,
            beside: None,
        };
        let written = serde_json::to_value(&class).unwrap();
        assert_eq!(written["at_least"], true, "a walk stopped at its bound");
        assert_eq!(written["cap"], Value::Null);
        class.at_least = false;
        let written = serde_json::to_value(&class).unwrap();
        assert!(written.get("at_least").is_none(), "absent when exact");
        let unknown = Space::of(None);
        assert_eq!((unknown.total, unknown.disk_low), (0, false));
    }

    /// §4.3 steps 2 and 8: a pass that finds nothing moved asks the budget for nothing, so it takes
    /// no second `stat` of the logs. In a process of its own, because other tests' passes run
    /// whatever budget and storage state are current.
    #[test]
    fn an_idle_pass_takes_no_figures() {
        if std::env::var_os(ALONE).is_none() {
            let own = "daemon::storage::tests::an_idle_pass_takes_no_figures";
            let out = Command::new(std::env::current_exe().unwrap())
                .args([own, "--exact", "--nocapture"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && said.contains("1 passed"),
                "{said}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let layout = DaemonLayout {
            root: root.to_path_buf(),
            etc: root.join("etc"),
        };
        std::fs::create_dir(layout.state_dir()).unwrap();
        let mut c = ApiConfig::new(layout.clone(), false);
        c.persist_auth = false;
        let api = ApiState::new(Arc::new(RwLock::new(DashboardState::new("t"))), c);
        let keys = ModeS::new(Zeroizing::new([7u8; 32]), [0x5d; 32]);
        let store = Arc::new(NodeState::new(root, &keys));
        let config = FabricConfig::production(&layout, None);
        let fabric = FabricHandle::detached(config, Persisted::default());
        let budget = budget::start(&layout, &store, None, &fabric);
        let run = tokio::runtime::Runtime::new().unwrap();
        run.block_on(start(&api, root, budget, &store, &fabric));

        let pass = |free: u64| {
            let (before, head) = (TAKEN.load(SeqCst), api.events.head());
            let disk = DiskSpace { free, total: 1000 };
            let ctx = PassCtx {
                disk: Some(disk),
                disk_low: disk.below_floor(),
                ..PassCtx::default()
            };
            budget::on_pass(&ctx);
            on_pass_end(&ctx);
            let taken = TAKEN.load(SeqCst) - before;
            (taken > 0, api.events.head() - head)
        };
        assert_eq!(pass(900), (false, 0), "the first pass");
        let svc = StateService::of(Arc::clone(&store));
        svc.put("agent/conversations", "c-1", "chat", b"{}")
            .unwrap();
        assert_eq!(pass(900), (true, 0), "an open store: it may have reclaimed");
        store.on_pass();
        store.on_pass();
        assert!(!store.is_open());
        assert_eq!(pass(900), (false, 0), "closed again");
        assert_eq!(pass(1), (true, 1), "`disk_low`");
        assert_eq!(pass(1), (false, 0), "still low");
    }
}
