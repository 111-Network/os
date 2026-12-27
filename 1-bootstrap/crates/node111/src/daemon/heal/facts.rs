//! Layer 9 (§6.2 the predicates' reads; §5.1 T0; row D13): the evaluator's facts
//! (`playbook::eval::Facts`, row D5) over the state `111d` already holds, for one incident.
//!
//! Each read is made when its predicate asks, so one no playbook names costs nothing:
//! `service_state`, `restarts_at_least` and `exit_is` the child's own two watches (`Supervised` in
//! `ApiState` ext); `service_reason` the row `Registry` publishes; `incident_count_at_least` the
//! count the run is for; `health_is` the health struct, and for the agent the answer the services
//! probe last kept in that row's `detail`; `file_exists` one `metadata()` call; `log_contains` the
//! tail of an own child's log, opened as its ring opens it (`storage::logs`): a regular file only,
//! no link followed and no FIFO waited for; `disk_free_below` the `statvfs` of `fabric/`
//! (of the root while there is none, as the capacity pass does); `unclean_exit` what the start step
//! read ([`LastRun`]); `component_enabled` the facts `Components::status` reads; `release_at_least`
//! the version this daemon started as. Reading a fact makes no request, opens no socket, spawns
//! nothing and waits for nobody; the three that touch the disk are why T0 runs off the runtime.
//!
//! **A service with two children** (meshmud and the presence reader are both `meshtastic`): its
//! state is `degraded` or `backoff` when either child's is, else its first child's; its exit is the
//! one the incident holds as evidence, else its first child's.
//!
//! **`component_enabled` does not call `Components::status`**: that waits behind an enable, which
//! can install for minutes, and the observer would wait with it; it also sizes the installed tree.
//! The control list and one look for that tree say the same (`tests/heal_observer.rs`).
//!
//! **`file_exists`**: `state` is `<root>/state`, `run` is `<root>/run` and `data` the node's root.
//! §6.2 names the three and says of none where it is. Nothing of ours makes a `<root>/run` today and
//! no shipped playbook asks for it: a root the node does not have holds no file, so the predicate is
//! false (§6.2).

use super::incident::{EvidenceKind, Fingerprint, Incident, NewEvidence};
use super::playbook::eval::{AgentProbe, Facts, TAIL_LINES};
use super::playbook::grammar::FileRoot;
use crate::calver::Calver;
use crate::daemon::components::manifest::Payload;
use crate::daemon::components::{registry, Components};
use crate::daemon::dashboard::api_v1::services::log_path;
use crate::daemon::dashboard::{ApiState, DashboardState};
use crate::daemon::fabric;
use crate::daemon::health::{evaluate, HealthStatus};
use crate::daemon::services::{log, Registry, ServiceId, Supervised};
use crate::daemon::storage::logs::kept;
use crate::daemon::supervise::{ChildControl, ChildState, ExitFacts};
use crate::util::fs::fd_path;
use mesh111::store::DiskSpace;
use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLockReadGuard};

/// How the run before this one ended, by the marker the start step found (§3.3 rule 1): `true` for
/// one still `clean: false`, `None` with no marker. The daemon's start puts it into `ApiState` ext,
/// as that marker is rewritten before anything else runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastRun(pub Option<bool>);

/// The daemon's facts for one T0 run of one incident (module doc).
pub struct DaemonFacts {
    api: Arc<ApiState>,
    of: Fingerprint,
    count: u64,
    /// The excerpt of its `exit` evidence.
    exit: Option<String>,
}

impl DaemonFacts {
    /// For `incident` as it stands: nothing is read yet.
    pub fn of(api: &Arc<ApiState>, incident: &Incident) -> DaemonFacts {
        let of = incident.fingerprint().clone();
        let exit = incident
            .evidence()
            .iter()
            .find(|e| e.kind() == EvidenceKind::Exit && e.reference() == of.subject())
            .map(|e| e.excerpt().to_string());
        DaemonFacts {
            api: Arc::clone(api),
            of,
            count: incident.count(),
            exit,
        }
    }

    fn children(&self, id: ServiceId) -> Vec<ChildControl> {
        self.api
            .ext::<Arc<Supervised>>()
            .map(|s| s.children(id).to_vec())
            .unwrap_or_default()
    }

    fn dash(&self) -> RwLockReadGuard<'_, DashboardState> {
        self.api.dash.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// `facts` are those of the exit the incident holds as evidence.
    fn holds(&self, id: ServiceId, facts: &ExitFacts) -> bool {
        self.of.subject() == id.as_str()
            && self
                .exit
                .as_deref()
                .is_some_and(|held| NewEvidence::exit(&self.of, facts).excerpt() == held)
    }
}

/// `path` open, held to a regular file by its descriptor: what is put in its place later is not read.
fn regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

impl Facts for DaemonFacts {
    fn child_state(&self, id: ServiceId) -> Option<ChildState> {
        let states: Vec<ChildState> = self.children(id).iter().map(ChildControl::state).collect();
        [ChildState::Degraded, ChildState::Backoff]
            .into_iter()
            .find(|s| states.contains(s))
            .or_else(|| states.first().copied())
    }

    fn exit_facts(&self, id: ServiceId) -> Option<ExitFacts> {
        let facts: Vec<ExitFacts> = self
            .children(id)
            .iter()
            .map(|c| *c.exits().borrow())
            .collect();
        facts
            .iter()
            .find(|f| self.holds(id, f))
            .or_else(|| facts.first())
            .copied()
    }

    fn service_reason(&self, id: ServiceId) -> Option<&str> {
        Some(self.api.ext::<Arc<Registry>>()?.get(id)?.reason_code)
    }

    fn incident_count(&self) -> u64 {
        self.count
    }

    fn daemon_health(&self) -> Option<HealthStatus> {
        Some(evaluate(&self.dash().components))
    }

    fn agent_probe(&self) -> Option<AgentProbe> {
        let row = self.api.ext::<Arc<Registry>>()?.get(ServiceId::Agent)?;
        let health = row.detail.get("health")?.as_object()?;
        match health.get("status").and_then(|s| s.as_u64()) {
            Some(code) => u16::try_from(code).ok().map(AgentProbe::Status),
            None => health.get("error").map(|_| AgentProbe::Unreachable),
        }
    }

    fn file_exists(&self, root: FileRoot, rel: &str) -> Option<bool> {
        let node = &self.api.layout.root;
        let dir = match root {
            FileRoot::State => self.api.layout.state_dir(),
            FileRoot::Run => node.join("run"),
            FileRoot::Data => node.clone(),
        };
        match std::fs::metadata(dir.join(rel)) {
            Ok(_) => Some(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Some(false),
            Err(_) => None,
        }
    }

    fn log_tail(&self, id: ServiceId) -> Option<Cow<'_, [String]>> {
        let path = log_path(&self.api, id)?;
        let log = regular(&path).ok()?;
        let whole = log.metadata().ok()?.len() <= log::WINDOW;
        let mut lines = log::tail(&fd_path(&log), TAIL_LINES).ok()??;
        // `log::tail`'s own rule, had it the path: a kept half that cannot be read hides nothing
        if whole && lines.len() < TAIL_LINES {
            let most = TAIL_LINES - lines.len();
            let older = regular(&kept(&path)).and_then(|f| log::tail(&fd_path(&f), most));
            if let Ok(Some(mut older)) = older {
                older.append(&mut lines);
                lines = older;
            }
        }
        Some(Cow::Owned(lines))
    }

    fn disk_space(&self) -> Option<DiskSpace> {
        let root = &self.api.layout.root;
        fabric::disk_space(&root.join(fabric::FABRIC_DIR)).or_else(|| fabric::disk_space(root))
    }

    fn unclean_exit(&self) -> Option<bool> {
        self.api.ext::<LastRun>()?.0
    }

    fn component_enabled(&self, id: &str) -> Option<bool> {
        let components = self.api.ext::<Components>()?;
        if components.controls().iter().any(|(on, _)| on == id) {
            return Some(true);
        }
        let c = components.get(id)?;
        let at = registry::Paths::of(&self.api.layout.root, c);
        let tree = match c.payload {
            Payload::Pip { .. } => at.venv,
            Payload::Binary { .. } | Payload::Unavailable { .. } => at.install,
        };
        std::fs::symlink_metadata(tree).is_ok().then_some(false)
    }

    fn release(&self) -> Option<Calver> {
        self.dash().version.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    //! What needs a supervised child or a component is `tests/heal_observer.rs`'s.
    use super::*;
    use crate::daemon::dashboard::ApiConfig;
    use crate::daemon::heal::incident::{Incidents, Mark, Occurrence};
    use crate::daemon::health::TransportHealth;
    use crate::daemon::services::{compute, ChildFacts, Facts as Tick, Probe};
    use crate::daemon::{intelligence::ChildDisplay, DaemonLayout};
    use std::sync::RwLock;

    fn api(root: &Path, version: &str) -> Arc<ApiState> {
        let layout = DaemonLayout {
            root: root.to_path_buf(),
            etc: root.join("etc"),
        };
        let mut cfg = ApiConfig::new(layout, false);
        cfg.persist_auth = false;
        ApiState::new(Arc::new(RwLock::new(DashboardState::new(version))), cfg)
    }

    /// The facts of an incident of `kb` that occurred `times` times.
    fn facts(api: &Arc<ApiState>, times: u64) -> DaemonFacts {
        let mut table = Incidents::new();
        let fp = Fingerprint::of("kb", "verify_failed").unwrap();
        let mut once = Occurrence::once(Mark::now(1));
        once.times = times;
        table.observe(fp, once).unwrap();
        let facts = DaemonFacts::of(api, table.iter().next().unwrap());
        facts
    }

    #[test]
    fn a_node_that_has_nothing_lacks_every_fact_but_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let api = api(tmp.path(), "dev");
        let f = facts(&api, 1);
        assert_eq!(f.incident_count(), 1);
        for id in ServiceId::ALL {
            assert_eq!((f.child_state(id), f.exit_facts(id)), (None, None));
            assert_eq!((f.service_reason(id), f.log_tail(id)), (None, None));
        }
        assert_eq!((f.agent_probe(), f.unclean_exit()), (None, None));
        assert_eq!((f.component_enabled("demo"), f.release()), (None, None));
        assert_eq!(f.daemon_health(), Some(HealthStatus::Error));
    }

    #[test]
    fn the_health_the_release_the_count_and_the_marker_are_read_as_they_stand() {
        let tmp = tempfile::tempdir().unwrap();
        let api = api(tmp.path(), "2026.12.24");
        let f = facts(&api, 7);
        assert_eq!(f.incident_count(), 7);
        assert_eq!(f.release(), "2026.12.24".parse().ok());
        {
            let c = &mut api.dash.write().unwrap().components;
            (c.identity, c.kb, c.transport) = (true, true, TransportHealth::Alive);
        }
        assert_eq!(f.daemon_health(), Some(HealthStatus::Ok));
        for marker in [Some(true), Some(false), None] {
            api.insert_ext(LastRun(marker));
            assert_eq!(f.unclean_exit(), marker);
        }
    }

    #[test]
    fn the_rows_code_and_the_agents_last_answer_are_the_registrys() {
        let tmp = tempfile::tempdir().unwrap();
        let api = api(tmp.path(), "t");
        let registry = Arc::new(Registry::new());
        api.insert_ext(Arc::clone(&registry));
        let f = facts(&api, 1);
        assert_eq!(f.service_reason(ServiceId::Agent), None, "no tick yet");
        // `AgentProbe::of` is what the probe's answers mean; the row must say the same
        for (display, answer) in [
            (ChildDisplay::Running, Probe::Status(200)),
            (ChildDisplay::Running, Probe::Status(503)),
            (ChildDisplay::Running, Probe::Unreachable("refused".into())),
            (ChildDisplay::Backoff, Probe::NotRun),
        ] {
            let tick = Tick {
                agent: ChildFacts {
                    display,
                    health: answer.clone(),
                    ..ChildFacts::default()
                },
                ..Tick::default()
            };
            registry.tick(compute(&tick), "t");
            assert_eq!(f.agent_probe(), AgentProbe::of(&answer), "{answer:?}");
        }
        let row = registry.get(ServiceId::Kb).unwrap();
        assert_eq!(f.service_reason(ServiceId::Kb), Some(row.reason_code));
    }

    #[test]
    fn a_file_is_looked_for_under_its_own_root() {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["state/heal", "run"] {
            std::fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        for file in ["state/heal/inbox", "run/111d.pid", "receipt.json"] {
            std::fs::write(tmp.path().join(file), "").unwrap();
        }
        let api = api(tmp.path(), "t");
        let f = facts(&api, 1);
        for (root, rel) in [
            (FileRoot::State, "heal/inbox"),
            (FileRoot::Run, "111d.pid"),
            (FileRoot::Data, "receipt.json"),
        ] {
            for at in [FileRoot::State, FileRoot::Run, FileRoot::Data] {
                assert_eq!(f.file_exists(at, rel), Some(at == root), "{at:?} {rel}");
            }
        }
        // a file where a directory was looked for is no answer
        assert_eq!(f.file_exists(FileRoot::Data, "receipt.json/x"), None);
    }

    fn make_fifo(at: &Path) {
        let c = std::ffi::CString::new(at.to_str().unwrap()).unwrap();
        // SAFETY: a plain syscall on a valid C string
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn a_log_is_read_only_from_a_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let api = api(tmp.path(), "t");
        let path = log_path(&api, ServiceId::Transport).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let f = facts(&api, 1);
        let text: String = (0..TAIL_LINES + 5).map(|n| format!("l{n}\n")).collect();
        std::fs::write(&path, text).unwrap();
        let tail = f.log_tail(ServiceId::Transport).unwrap();
        assert_eq!((tail.len(), tail[0].as_str()), (TAIL_LINES, "l5"));
        // neither followed nor waited for
        let aside = path.with_extension("aside");
        std::fs::rename(&path, &aside).unwrap();
        std::os::unix::fs::symlink(&aside, &path).unwrap();
        assert_eq!(f.log_tail(ServiceId::Transport), None);
        std::fs::remove_file(&path).unwrap();
        make_fifo(&path);
        assert_eq!(f.log_tail(ServiceId::Transport), None);
        // just rotated: the kept half is read on, if it is one
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "new\n").unwrap();
        std::fs::write(kept(&path), "old\n").unwrap();
        let tail = f.log_tail(ServiceId::Transport).unwrap();
        assert_eq!(tail.as_ref(), ["old", "new"]);
        std::fs::remove_file(kept(&path)).unwrap();
        make_fifo(&kept(&path));
        let tail = f.log_tail(ServiceId::Transport).unwrap();
        assert_eq!(tail.as_ref(), ["new"]);
        assert_eq!(f.log_tail(ServiceId::Kb), None, "no child of its own");
    }

    /// A look at the name before the open would lose this race within a few reads, and stand at the
    /// FIFO for good.
    #[test]
    fn a_fifo_that_takes_a_logs_place_at_any_moment_holds_no_reader() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        let api = api(tmp.path(), "t");
        let path = log_path(&api, ServiceId::Transport).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "new\n").unwrap();
        let (fifo, new) = (path.with_extension("fifo"), path.with_extension("new"));
        let f = facts(&api, 1);
        let (done, read) = std::sync::mpsc::channel();
        let over = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&over);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Some(lines) = f.log_tail(ServiceId::Transport) {
                    assert_eq!(lines.as_ref(), ["new"]);
                }
            }
            done.send(f.log_tail(ServiceId::Transport).is_some())
                .unwrap();
        });
        for _ in 0..5000 {
            make_fifo(&fifo);
            std::fs::rename(&fifo, &path).unwrap();
            std::fs::write(&new, "new\n").unwrap();
            std::fs::rename(&new, &path).unwrap();
        }
        over.store(true, Ordering::Relaxed);
        let read = read.recv_timeout(std::time::Duration::from_secs(20));
        assert!(read.expect("the reader stands at a FIFO"));
    }

    #[test]
    fn the_disk_is_the_fabrics_or_while_it_has_none_the_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let there = api(tmp.path(), "t");
        assert!(facts(&there, 1).disk_space().unwrap().total > 0);
        let gone = api(&tmp.path().join("gone"), "t");
        assert_eq!(facts(&gone, 1).disk_space(), None);
    }
}
