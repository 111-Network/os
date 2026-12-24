//! Layer 8 (`os/8-storage/README.md` §4.1, §15.4 "Space set aside", §18 G14 (10); row D13): the
//! figures of the Storage page that need a walk.
//!
//! **What is walked**, one walk each, regular files counted and no link followed (as
//! [`tree_bytes`](crate::daemon::components::registry::tree_bytes) counts): `updates` (`releases/`,
//! `state/staging/` and the blobs of the release the origin holds, never a dataset beside them),
//! `bridge` (`bridge/`), `kb` (`current/share/kb/`), and beside the `agent` class its spool
//! (`agent/proposals/` with `agent/tasks/`), `agent/work/` and `agent/legacy-v0/`. The last three are
//! no part of the class's own bytes (the store's `ns_totals`), which the budget counts. `components`
//! is the registry's cached and installed bytes.
//!
//! **When**: on request only ([`Walks::figures`]). The answer is kept until a release flip
//! (`current`'s target changed), a component change ([`component_changed`]) or [`KEPT`], a time
//! compared on the next request, so a page refresh or the agent reading in a loop walks at most once
//! a minute; a change made while a walk runs is not hidden by it.
//!
//! **How far**: a walk stops at [`ENTRIES_MAX`] entries, and says so: its figure is a lower bound
//! ([`Walk::at_least`]), as it is when a directory did not read or lies deeper than [`DEPTH_MAX`].
//! `agent/work/` holds what third-party programs wrote, some while it is walked: every directory is
//! opened through its parent's descriptor and never through a link, so no walk leaves its tree.
//!
//! **Never adds** (§1 rule 2): a walk on the pass, a timer, a task; what is kept is the figures.

use super::reclaim::{open_under, Dir};
use crate::daemon::components::manifest::Component;
use crate::daemon::components::registry;
use crate::daemon::origin::{is_sha256_hex, BLOB_DIR, MANIFEST_NAME, ORIGIN_DIR};
use crate::manifest::MANIFEST_MAX_BYTES;
use serde::Serialize;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long the figures are kept (§4.1; default, measured at build).
pub const KEPT: Duration = Duration::from_secs(60);
/// The entries one walk reads at most (§4.1; default, measured at build).
pub const ENTRIES_MAX: usize = 100_000;
/// The levels one walk goes down at most: it holds one descriptor open per level.
const DEPTH_MAX: usize = 64;

/// One walked figure (§16.2 `StorageWalk`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Walk {
    /// The bytes of the regular files counted.
    pub bytes: u64,
    /// The walk did not see everything: `bytes` is a lower bound.
    pub at_least: bool,
}

/// What stands beside the `agent` class (§16.2 `StorageClass.beside`), never part of its bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Beside {
    /// `agent/proposals/` and `agent/tasks/` (§2.4).
    pub spool: Walk,
    /// `agent/work/` (§2.6).
    pub work: Walk,
    /// `agent/legacy-v0/` (§2.5).
    pub legacy_v0: Walk,
}

/// The figures of one request (§4.1's `updates`, `components`, `bridge`, `kb`, and `beside`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Figures {
    pub updates: Walk,
    /// The registry's figure, its walks its own: never a lower bound.
    pub components: u64,
    pub bridge: Walk,
    pub kb: Walk,
    pub beside: Beside,
}

/// The walked figures of one node root and what they were taken under.
#[derive(Debug)]
pub struct Walks {
    root: PathBuf,
    entries: usize,
    /// Bumped by every component change.
    changes: AtomicU64,
    kept: Mutex<Option<Kept>>,
}

#[derive(Debug)]
struct Kept {
    at: Instant,
    changes: u64,
    /// `current`'s target.
    release: Option<PathBuf>,
    figures: Figures,
}

/// The walks asked for in this process, by node root (one in the daemon).
static ALL: Mutex<Vec<Arc<Walks>>> = Mutex::new(Vec::new());

/// A component of the node at `root` was enabled, disabled, or had its files or its cache changed
/// (`N/components/mod.rs`): the next request walks again. Waits for no walk; nothing when no figure
/// was ever asked for.
pub fn component_changed(root: &Path) {
    if let Some(w) = lock(&ALL).iter().find(|w| w.root == root) {
        w.changes.fetch_add(1, SeqCst);
    }
}

impl Walks {
    /// The walks of the node at `root`.
    pub fn of(root: &Path) -> Arc<Walks> {
        let mut all = lock(&ALL);
        if let Some(w) = all.iter().find(|w| w.root == root) {
            return Arc::clone(w);
        }
        let w = Arc::new(Walks::new(root, ENTRIES_MAX));
        all.push(Arc::clone(&w));
        w
    }

    fn new(root: &Path, entries: usize) -> Walks {
        Walks {
            root: root.to_path_buf(),
            entries,
            changes: AtomicU64::new(0),
            kept: Mutex::new(None),
        }
    }

    /// The figures, walked now unless the kept ones still hold; `declared` is the registry's list
    /// (`Components::declared`). Blocking, up to seconds on an SD card: run it off the runtime's
    /// workers. Of two requests at once the second waits for the first one's walk.
    pub fn figures(&self, declared: &[Component]) -> Figures {
        self.figures_at(Instant::now(), declared)
    }

    fn figures_at(&self, now: Instant, declared: &[Component]) -> Figures {
        let mut kept = lock(&self.kept);
        let changes = self.changes.load(SeqCst);
        let release = fs::read_link(self.root.join("current")).ok();
        if let Some(k) = kept.as_ref() {
            if k.changes == changes
                && k.release == release
                && now.saturating_duration_since(k.at) < KEPT
            {
                return k.figures;
            }
        }
        let started = Instant::now();
        let figures = self.walk_all(declared);
        *kept = Some(Kept {
            // from the walk's end: one longer than KEPT must not start the next at once
            at: now + started.elapsed(),
            changes,
            release,
            figures,
        });
        figures
    }

    fn walk_all(&self, declared: &[Component]) -> Figures {
        let components = declared
            .iter()
            .map(|c| registry::facts(&self.root, c))
            .flat_map(|f| [f.cached_bytes, f.installed_bytes])
            .flatten()
            .fold(0, u64::saturating_add);
        Figures {
            updates: self.updates(),
            components,
            bridge: self.walk(&self.root, &[&["bridge"]]),
            // `current` is the release's own link
            kb: self.walk(&self.root.join("current"), &[&["share", "kb"]]),
            beside: Beside {
                spool: self.walk(&self.root, &[&["agent", "proposals"], &["agent", "tasks"]]),
                work: self.walk(&self.root, &[&["agent", "work"]]),
                legacy_v0: self.walk(&self.root, &[&["agent", "legacy-v0"]]),
            },
        }
    }

    /// One walk over the trees at `below` under `base`.
    fn walk(&self, base: &Path, below: &[&[&str]]) -> Walk {
        let mut w = Walker::new(self.entries);
        for names in below {
            w.tree(base, names);
        }
        w.walk
    }

    /// `releases/`, `state/staging/`, and of the origin's blobs those its release pins: datasets lie
    /// beside them (§5.1) and are a class of their own.
    fn updates(&self) -> Walk {
        let mut w = Walker::new(self.entries);
        w.tree(&self.root, &["releases"]);
        w.tree(&self.root, &["state", "staging"]);
        let text = self.origin_manifest().unwrap_or_default();
        let pins: HashSet<&str> = text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| is_sha256_hex(word))
            .collect();
        if !pins.is_empty() {
            if let Some(blobs) = w.open(&self.root, &["state", ORIGIN_DIR, BLOB_DIR]) {
                w.read(&blobs, |n| n.to_str().is_some_and(|n| pins.contains(n)));
            }
        }
        w.walk
    }

    /// The text of the release manifest the origin holds (admitted only once verified, Layer 7
    /// §9.1); `None` with none.
    fn origin_manifest(&self) -> Option<String> {
        let origin = open_under(&self.root, &["state", ORIGIN_DIR]).ok()??;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(origin.at(MANIFEST_NAME))
            .ok()?;
        let max = MANIFEST_MAX_BYTES as u64;
        if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= max) {
            return None;
        }
        let mut text = String::new();
        file.take(max).read_to_string(&mut text).ok()?;
        Some(text)
    }
}

/// One walk: what it counted and the entries it may still read.
struct Walker {
    left: usize,
    /// The entry bound was met.
    stopped: bool,
    walk: Walk,
}

impl Walker {
    fn new(entries: usize) -> Walker {
        Walker {
            left: entries,
            stopped: false,
            walk: Walk::default(),
        }
    }

    /// The directory `names` below `base`; one that is not there counts nothing.
    fn open(&mut self, base: &Path, names: &[&str]) -> Option<Dir> {
        open_under(base, names).unwrap_or_else(|_| {
            self.walk.at_least = true;
            None
        })
    }

    /// Count the tree `names` below `base`.
    fn tree(&mut self, base: &Path, names: &[&str]) {
        let Some(top) = self.open(base, names) else {
            return;
        };
        let below = self.read(&top, |_| true);
        let mut open = vec![(top, below)];
        while let (false, Some((dir, below))) = (self.stopped, open.last_mut()) {
            let Some(name) = below.pop() else {
                open.pop();
                continue;
            };
            match Dir::open(&dir.at(&name)) {
                Ok(_) if open.len() >= DEPTH_MAX => self.walk.at_least = true,
                Ok(dir) => {
                    let below = self.read(&dir, |_| true);
                    open.push((dir, below));
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(_) => self.walk.at_least = true,
            }
        }
    }

    /// Count `dir`'s own files that `counts` names, and answer its directories.
    fn read(&mut self, dir: &Dir, counts: impl Fn(&OsStr) -> bool) -> Vec<OsString> {
        let mut below = Vec::new();
        let Ok(entries) = fs::read_dir(dir.path()) else {
            self.walk.at_least = true;
            return below;
        };
        for entry in entries {
            if self.left == 0 {
                self.stopped = true;
                self.walk.at_least = true;
                break;
            }
            self.left -= 1;
            // the entry's own type and size, a link's never its target's
            let read = entry.and_then(|e| Ok((e.file_name(), e.metadata()?)));
            match read {
                Ok((name, m)) if m.is_dir() => below.push(name),
                Ok((name, m)) if m.is_file() && counts(&name) => {
                    self.walk.bytes = self.walk.bytes.saturating_add(m.len());
                }
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(_) => self.walk.at_least = true,
            }
        }
        below
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::components::{
        manifest, Components, ComponentsConfig, Dependencies, RemoveError, Wiring,
    };
    use crate::daemon::ports::PortTable;
    use crate::daemon::services::ServiceId;
    use crate::daemon::state::service::{Class, StateService, SPOOL};
    use crate::daemon::state::NodeState;
    use crate::daemon::supervise::ChildControl;
    use crate::testkit::MockRunner;
    use crate::util::hash::sha256_bytes;
    use crate::util::run::Output;
    use std::os::unix::fs::symlink;

    const BIN: &[u8] = b"#!/bin/sh\nexec cat\n";

    struct Node {
        dir: tempfile::TempDir,
        now: Instant,
    }

    impl Node {
        fn new() -> Node {
            let n = Node {
                dir: tempfile::tempdir().unwrap(),
                now: Instant::now(),
            };
            n.file("releases/2026.1.1/share/kb/a.md", 10);
            n.file("releases/2026.1.1/bin/111", 100);
            n.file("releases/2026.2.1/share/kb/a.md", 20);
            n.flip("2026.1.1");
            n
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn file(&self, rel: &str, len: usize) {
            let p = self.root().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, vec![b'x'; len]).unwrap();
        }

        /// The release flip as the root helper makes it: a new link renamed over `current`.
        fn flip(&self, calver: &str) {
            let tmp = self.root().join("current.new");
            symlink(Path::new("releases").join(calver), &tmp).unwrap();
            fs::rename(tmp, self.root().join("current")).unwrap();
        }

        fn walks(&self, entries: usize) -> Walks {
            Walks::new(self.root(), entries)
        }

        /// The figures `secs` after the start.
        fn at(&self, w: &Walks, secs: u64) -> Figures {
            w.figures_at(self.now + Duration::from_secs(secs), &[])
        }
    }

    fn exact(bytes: u64) -> Walk {
        Walk {
            bytes,
            at_least: false,
        }
    }

    fn at_least(bytes: u64) -> Walk {
        Walk {
            bytes,
            at_least: true,
        }
    }

    #[test]
    fn two_reads_within_a_minute_walk_once_and_a_later_one_walks_again() {
        let n = Node::new();
        let w = n.walks(ENTRIES_MAX);
        n.file("bridge/lxmf/state.db", 7);
        let first = n.at(&w, 0);
        assert_eq!((first.updates, first.kb), (exact(130), exact(10)));
        assert_eq!(first.bridge, exact(7));
        // every tree grows: the second read says what the first walk saw
        n.file("bridge/lxmf/log", 1);
        n.file("releases/2026.1.1/share/kb/b.md", 1);
        n.file("state/staging/x", 1);
        assert_eq!(n.at(&w, 30), first);
        assert_eq!(n.at(&w, 59), first);
        let later = n.at(&w, 62);
        assert_eq!((later.updates, later.kb), (exact(132), exact(11)));
        assert_eq!(later.bridge, exact(8));
    }

    #[test]
    fn a_release_flip_between_two_reads_walks_again() {
        let n = Node::new();
        let w = n.walks(ENTRIES_MAX);
        assert_eq!(n.at(&w, 0).kb, exact(10));
        n.file("bridge/lxmf/state.db", 7);
        n.flip("2026.2.1");
        let f = n.at(&w, 1);
        assert_eq!((f.kb, f.bridge), (exact(20), exact(7)));
        n.file("bridge/lxmf/log", 1);
        assert_eq!(n.at(&w, 2), f, "and keeps that walk");
    }

    struct NoDeps;

    impl Dependencies for NoDeps {
        fn child(&self, _: ServiceId) -> Option<ChildControl> {
            None
        }
        fn serving(&self, _: ServiceId) -> bool {
            false
        }
    }

    fn components(root: &Path) -> Components {
        let toml = format!(
            "id = \"demo\"\nadapter = \"app:demo\"\ntitle = \"Demo\"\n[payload]\n\
             kind = \"binary\"\nurl = \"https://example.invalid/dl/demo-bin\"\nsha256 = \"{}\"\n\
             size = {}\n[run]\nprogram = \"demo-bin\"\nports = []\nhealth = \"none\"\n[license]\n\
             spdx = \"MPL-2.0\"\nread_at = \"https://example.invalid/L\"\n\
             notice = \"Test notice. You install it.\"\n",
            sha256_bytes(BIN),
            BIN.len(),
        );
        let list = manifest::load(&[("demo.toml".into(), toml.into_bytes())]);
        assert_eq!(list.len(), 1, "the test declaration registers");
        Components::new(
            ComponentsConfig::new(root),
            list,
            Wiring {
                cmd: Arc::new(MockRunner::new(Vec::<(String, Output)>::new())),
                ports: Arc::new(PortTable::new()),
                deps: Arc::new(NoDeps),
                tick: Arc::new(|| 0),
            },
        )
    }

    #[tokio::test]
    async fn each_component_change_between_two_reads_walks_again() {
        let n = Node::new();
        fs::create_dir_all(n.root().join("state")).unwrap();
        let comps = components(n.root());
        let ack = comps.declared()[0].notice_hash();
        let w = Walks::of(n.root());
        let cached = BIN.len() as u64;
        let read = || w.figures(comps.declared());
        // whether a file added since the last read is in this one
        let mut mark = 0;
        let mut walked = || {
            let before = read().bridge.bytes;
            mark += 1;
            n.file(&format!("bridge/mark/{mark}"), 1);
            assert_eq!(read().bridge.bytes, before, "no change: the kept figures");
            before
        };
        fs::create_dir_all(n.root().join("cache/packages/demo")).unwrap();
        fs::write(n.root().join("cache/packages/demo/demo-bin"), BIN).unwrap();
        assert_eq!(read().components, cached);

        let before = walked();
        comps.enable("demo", Some(&ack)).await.unwrap();
        assert!(read().bridge.bytes > before, "enable");
        assert!(read().components >= 2 * cached, "cached and installed");

        let before = walked();
        assert!(matches!(
            comps.remove_files("demo").await,
            Err(RemoveError::Running)
        ));
        assert_eq!(read().bridge.bytes, before, "a refusal changed nothing");
        comps.disable("demo").await.unwrap();
        assert!(read().bridge.bytes > before, "disable");

        let before = walked();
        comps.remove_files("demo").await.unwrap();
        assert!(read().bridge.bytes > before, "remove files");
        assert_eq!(read().components, cached);

        let before = walked();
        comps.remove_cache("demo").await.unwrap();
        assert!(read().bridge.bytes > before, "a cache write");
        assert_eq!(read().components, 0);
    }

    #[test]
    fn a_tree_over_the_bound_stops_the_walk_and_reports_a_lower_bound() {
        let n = Node::new();
        let w = Walks::of(n.root());
        fs::create_dir_all(n.root().join("bridge/a")).unwrap();
        for i in 0..99_999 {
            fs::File::create(n.root().join(format!("bridge/a/{i}"))).unwrap();
        }
        assert_eq!(w.figures(&[]).bridge, exact(0), "100,000 entries are read");
        n.file("bridge/b/x", 1);
        component_changed(n.root());
        assert!(w.figures(&[]).bridge.at_least);
    }

    #[test]
    fn every_walk_has_its_own_bound() {
        let n = Node::new();
        for dir in ["bridge", "agent/work/t-1", "agent/legacy-v0"] {
            for i in 0..5 {
                n.file(&format!("{dir}/{i}"), 1);
            }
        }
        // one bound over the two directories of the spool, as over the three of `updates`
        for i in 0..3 {
            n.file(&format!("{}/p-{i}.json", SPOOL[0]), 1);
            n.file(&format!("{}/t-{i}.json", SPOOL[1]), 1);
        }
        let f = n.at(&n.walks(5), 0);
        assert_eq!(f.bridge, exact(5));
        assert_eq!(f.beside.legacy_v0, exact(5));
        assert_eq!(f.beside.work, at_least(4), "the task's directory is one");
        assert_eq!(f.beside.spool, at_least(5));
        assert_eq!(f.kb, exact(10));
        assert!(f.updates.at_least);
        let f = n.at(&n.walks(6), 0);
        assert_eq!((f.beside.spool, f.beside.work), (exact(6), exact(5)));
    }

    #[test]
    fn the_agent_rows_three_figures_walk_once_and_stay_out_of_the_class() {
        let n = Node::new();
        let store = Arc::new(NodeState::new(
            n.root(),
            &mesh111::keys::ModeS::new(zeroize::Zeroizing::new([7u8; 32]), [0x5d; 32]),
        ));
        let svc = StateService::of(store);
        svc.put(SPOOL[1], "t-1", "done", b"{}").unwrap();
        let class = || svc.usage_of(Class::Agent).unwrap().bytes;
        let held = class();
        let w = n.walks(ENTRIES_MAX);
        n.file("agent/proposals/p-1.json", 1000);
        n.file("agent/tasks/t-2.json", 200);
        n.file("agent/work/t-1/home/x", 30_000);
        n.file("agent/legacy-v0/events.jsonl", 4000);
        let beside = Beside {
            spool: exact(1200),
            work: exact(30_000),
            legacy_v0: exact(4000),
        };
        assert_eq!(n.at(&w, 0).beside, beside);
        for dir in ["proposals", "tasks", "work/t-1", "legacy-v0"] {
            n.file(&format!("agent/{dir}/more"), 1);
        }
        assert_eq!(n.at(&w, 59).beside, beside, "one walk each");
        let later = n.at(&w, 62).beside;
        assert_eq!((later.spool, later.work), (exact(1202), exact(30_001)));
        assert_eq!(later.legacy_v0, exact(4001));
        assert_eq!(class(), held);
        let json = serde_json::to_value(beside).unwrap();
        let walk = |bytes: u64| serde_json::json!({"bytes": bytes, "at_least": false});
        let want = serde_json::json!({"spool": walk(1200), "work": walk(30_000),
            "legacy_v0": walk(4000)});
        assert_eq!(json, want, "the contract's `beside`");
    }

    #[test]
    fn no_walk_follows_a_link_or_leaves_its_tree() {
        let n = Node::new();
        let out = tempfile::tempdir().unwrap();
        fs::write(out.path().join("big"), vec![b'x'; 5000]).unwrap();
        n.file("agent/work/t-1/x", 1);
        symlink(out.path(), n.root().join("agent/work/t-1/dir")).unwrap();
        symlink(out.path().join("big"), n.root().join("agent/work/t-1/file")).unwrap();
        symlink("..", n.root().join("agent/work/t-1/up")).unwrap();
        symlink(out.path(), n.root().join("agent/legacy-v0")).unwrap();
        let f = n.at(&n.walks(ENTRIES_MAX), 0).beside;
        assert_eq!(f.work, exact(1));
        assert_eq!(f.legacy_v0, at_least(0), "not a directory of ours: unread");
        assert_eq!(f.spool, exact(0), "nothing there is nothing");
        // deeper than a walk goes: counted down to there
        let mut deep = n.root().join("agent/work/t-2");
        for _ in 0..2 * DEPTH_MAX {
            fs::create_dir_all(&deep).unwrap();
            fs::write(deep.join("f"), "x").unwrap();
            deep.push("d");
        }
        let f = n.at(&n.walks(ENTRIES_MAX), 0).beside;
        assert_eq!(f.work, at_least(1 + DEPTH_MAX as u64 - 1));
    }

    #[test]
    fn updates_counts_the_blobs_the_origins_release_pins_and_no_dataset() {
        let n = Node::new();
        let (release, dataset) = ("ab".repeat(32), "cd".repeat(32));
        n.file(&format!("state/origin/blob/{release}"), 1000);
        n.file(&format!("state/origin/blob/{dataset}"), 50_000);
        n.file("state/staging/payload", 3);
        let updates = || n.at(&n.walks(ENTRIES_MAX), 0).updates;
        assert_eq!(updates(), exact(133), "no release held");
        let manifest = n.root().join("state/origin").join(MANIFEST_NAME);
        fs::write(&manifest, format!("[[payload]]\nsha256 = \"{release}\"\n")).unwrap();
        assert_eq!(updates(), exact(1133));
        // not a manifest this node would have admitted
        fs::write(
            &manifest,
            format!("{release} {}", "x".repeat(MANIFEST_MAX_BYTES)),
        )
        .unwrap();
        assert_eq!(updates(), exact(133));
    }
}
