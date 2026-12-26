//! Layer 9 (§5.1 the tiers; §2.1 the ladder; §6.3 a playbook parsed for an open incident; §5.2 the
//! fold; §5.3 containment; §12.4; §12.5): diagnosis. Row D13 fills T0 and the ladder. To come in
//! this file: D23 (T1: one model task, the fold and the containment), D42 (the T2 branch) and D54
//! (the one-task queue a hub's delegated run shares).
//!
//! **T0** ([`T0::run`]). The observer calls it once per read with the incidents that read changed.
//! An open one among them opened, recurred or went `Degraded`, and the playbook whose `[match]` is
//! its fingerprint is evaluated over the daemon's state (`facts`): the record takes the checks, the
//! causes ruled out and, for exactly one satisfied cause, the diagnosis, `by: t0`
//! (`Incidents::record_t0`). It runs before the read's `incident` frames, so the frame that says an
//! incident opened says why. What closed is not evaluated; what a person dismissed and recurs is,
//! as only a changed cause opens it again (§14.2). The incidents opened before the observer
//! started, the start facts, are evaluated at its first read (§3.3 rule 5); each one a playbook
//! serves is then one more frame. Nothing else runs it: no timer, no heartbeat, no fact that
//! changed by itself.
//!
//! **The playbook** is read and parsed once per open and held until its incident closes, whoever
//! closed it (every module that closes one publishes a frame, which wakes the observer): an idle
//! node holds none (§6.3). A dismissed incident is closed, so each recurrence of one reads it again.
//! One with more causes than a record takes is not run in part but not at all, like one that no
//! longer parses; stderr says so once a playbook.
//!
//! **The ladder** (§2.1). `heal.autonomy` is asked at each read: `observe` evaluates nothing and
//! drops what was held; `diagnose` and `propose` run T0. An incident recorded under `observe` is
//! evaluated when it next recurs, not when the setting changes.
//!
//! **Off the runtime.** The start scan of the playbooks (§6.3; begun at the observer's first read),
//! `heal.json`, a playbook, a log's tail and `statvfs` are the disk's to answer, so a run is one
//! short-lived thread the observer waits for, with the table unlocked, and for [`WAIT`] at most: on
//! a card that does not answer it goes on observing. One evaluation at a time: what changes
//! meanwhile is evaluated once the late one ended, whose result the observer's next read takes. The
//! thread is not one of the runtime's blocking pool, which the daemon's exit would wait for. No
//! request leaves and no model is started, stopped or asked.
//!
//! **What no tier explains** reads `unable_to_diagnose` ([`unable_to_diagnose`]), computed from the
//! record and never stored (§14.2). Where the `model` row is live several causes or none become
//! T1's question (row D23); a member with `heal.ask_hub` on asks its home hub (row D42).

use super::facts::DaemonFacts;
use super::incident::{
    Fingerprint, Incident, IncidentId, Outcome, T0Result, TableError, MAX_CAUSES,
};
use super::observer::Table;
use super::playbook::eval::evaluate_held;
use super::playbook::{self, Held, Library, Opened};
use super::settings;
use crate::daemon::dashboard::ApiState;
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot::{self, error::TryRecvError};

/// The longest the observer waits for one run (module doc): past it an incident's first frame goes
/// without its diagnosis, and the diagnosis is a frame of its own.
const WAIT: Duration = Duration::from_secs(5);

/// The playbooks of the running release (§6.3), one table per daemon in `ApiState` ext, scanned by
/// its first caller.
pub fn library(api: &ApiState) -> Arc<Library> {
    if let Some(library) = api.ext() {
        return library;
    }
    let release = api
        .dash
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .version
        .clone();
    // scanned outside the ext lock: every route takes it
    let library = Arc::new(Library::scan(&playbook::dir(&api.layout), &release));
    api.ext_or_insert_with(|| library)
}

/// Layer 9's settings (§17.1), one handle per daemon in `ApiState` ext, read by its first caller.
pub fn settings(api: &ApiState) -> settings::Handle {
    if let Some(handle) = api.ext() {
        return handle;
    }
    let (handle, why) = settings::Handle::open(&api.layout.state_dir());
    if let Some(why) = why {
        eprintln!("111 heal: {}: {why}", settings::HEAL_FILE);
    }
    api.ext_or_insert_with(|| handle)
}

/// An open incident no tier found a cause for (§5.1, §14.2). One nothing evaluated, under
/// `observe`, reads `open`.
pub fn unable_to_diagnose(incident: &Incident) -> bool {
    incident.is_open() && incident.evidence_hash().is_some() && incident.diagnosis().is_none()
}

/// The first tier, held by the observer (module doc).
pub struct T0 {
    table: Table,
    /// The open incidents evaluated, each with its playbook if one serves it.
    held: Vec<(IncidentId, Option<Held>)>,
    /// To be evaluated: at first those opened before the observer's first read and never evaluated.
    owed: Vec<IncidentId>,
    /// The run that outlived its wait.
    late: Option<oneshot::Receiver<Vec<Ran>>>,
    /// The start scan is still to be made.
    first: bool,
    /// The playbooks stderr was told are not run, one entry a line.
    said: Vec<String>,
    wait: Duration,
}

impl T0 {
    /// Reads no file: the first run does.
    pub fn of(api: &ApiState) -> T0 {
        let table = Table::of(api);
        let owed = table
            .lock()
            .iter()
            .filter(|i| i.is_open() && i.evidence_hash().is_none())
            .map(|i| i.id().clone())
            .collect();
        T0 {
            table,
            held: Vec::new(),
            owed,
            late: None,
            first: true,
            said: Vec::new(),
            wait: WAIT,
        }
    }

    /// Evaluate what the observer's read opened or bumped, `changed`, to which an earlier incident
    /// diagnosed now is added.
    pub async fn run(&mut self, api: &Arc<ApiState>, changed: &mut Vec<IncidentId>) {
        // with no handle yet the run reads the file itself, and nothing is held
        let observes = api
            .ext::<settings::Handle>()
            .is_some_and(|s| !s.autonomy().diagnoses());
        if !(self.held.is_empty() && self.owed.is_empty()) {
            let table = self.table.lock();
            let open = |id: &IncidentId| table.get(id).is_some_and(Incident::is_open);
            self.held.retain(|(id, _)| open(id));
            // what was put off and closed since is over; of what is closed only a recurrence counts
            self.owed.retain(open);
        }
        for id in changed.iter() {
            if !self.owed.contains(id) {
                self.owed.push(id.clone());
            }
        }
        if let Some(mut late) = self.late.take() {
            match late.try_recv() {
                Ok(ran) if !observes => self.record(ran, changed),
                Err(TryRecvError::Empty) => self.late = Some(late),
                Ok(_) | Err(TryRecvError::Closed) => {}
            }
        }
        if observes {
            self.held.clear();
            self.owed.clear();
        }
        if self.late.is_some() {
            return;
        }
        let due = self.due(api);
        let nothing = due.is_empty();
        if !std::mem::take(&mut self.first) && nothing {
            return;
        }
        let (done, mut ran) = oneshot::channel();
        let at = Arc::clone(api);
        let evaluate = move || {
            let library = library(&at);
            let ran = if settings(&at).autonomy().diagnoses() {
                due.into_iter().map(|d| d.run(&library)).collect()
            } else {
                Vec::new()
            };
            let _ = done.send(ran);
        };
        let thread = std::thread::Builder::new().name("111d-t0".into());
        if let Err(e) = thread.spawn(evaluate) {
            eprintln!("111 heal: no evaluation: {e}");
            return;
        }
        if nothing {
            return; // the start scan alone: nobody waits for it
        }
        match tokio::time::timeout(self.wait, &mut ran).await {
            Ok(Ok(ran)) => self.record(ran, changed),
            Ok(Err(_)) => eprintln!("111 heal: an evaluation did not end"),
            Err(_) => {
                eprintln!("111 heal: an evaluation takes long: observing goes on without it");
                self.late = Some(ran);
            }
        }
    }

    /// Those owed an evaluation, each with the playbook held for it.
    fn due(&mut self, api: &Arc<ApiState>) -> Vec<Due> {
        let table = self.table.lock();
        let mut due = Vec::new();
        for id in std::mem::take(&mut self.owed) {
            // what closed is not evaluated, but one a person dismissed that recurred is
            let Some(incident) = table
                .get(&id)
                .filter(|i| i.is_open() || i.outcome() == Outcome::Dismissed)
            else {
                continue;
            };
            let held = self.held.iter().position(|(h, _)| *h == id);
            due.push(Due {
                fp: incident.fingerprint().clone(),
                dismissed: !incident.is_open(),
                playbook: held.map(|i| self.held.swap_remove(i).1),
                facts: DaemonFacts::of(api, incident),
                id,
            });
        }
        due
    }

    /// A run's results into the table, and its playbooks held again.
    fn record(&mut self, ran: Vec<Ran>, changed: &mut Vec<IncidentId>) {
        let mut table = self.table.lock();
        for Ran {
            id,
            dismissed,
            playbook,
            result,
            not_run,
        } in ran
        {
            if let Some(NotRun { slug, why }) = not_run.filter(|n| !self.said.contains(&n.slug)) {
                eprintln!("111 heal: {slug} not run: {why}");
                self.said.push(slug);
            }
            // closed by a person while it was evaluated: theirs is the last word
            if !dismissed && !table.get(&id).is_some_and(Incident::is_open) {
                continue;
            }
            match table.record_t0(&id, result) {
                Ok(_) | Err(TableError::NotHeld) => {}
                Err(e) => eprintln!("111 heal: a diagnosis not recorded: {e}"),
            }
            if playbook.is_some() && !changed.contains(&id) {
                changed.push(id.clone());
            }
            if table.get(&id).is_some_and(Incident::is_open) {
                self.held.push((id, playbook));
            }
        }
    }
}

/// One incident to evaluate.
struct Due {
    id: IncidentId,
    fp: Fingerprint,
    dismissed: bool,
    /// What its open found; `None` for one that just opened.
    playbook: Option<Option<Held>>,
    facts: DaemonFacts,
}

/// One incident evaluated, its playbook handed back.
struct Ran {
    id: IncidentId,
    dismissed: bool,
    playbook: Option<Held>,
    result: T0Result,
    not_run: Option<NotRun>,
}

/// A playbook that serves an incident and was not run.
struct NotRun {
    slug: String,
    why: String,
}

impl Due {
    fn run(self, library: &Library) -> Ran {
        let (playbook, mut not_run) = match self.playbook {
            Some(found) => (found, None),
            None => match open(library, &self.fp) {
                Ok(found) => (found, None),
                Err(not_run) => (None, Some(not_run)),
            },
        };
        // with none the empty result still takes the exit into the evidence hash (§3.5)
        let result = playbook.as_ref().map(|held| {
            evaluate_held(held, &self.facts)
                .t0_result()
                .unwrap_or_else(|e| {
                    not_run = Some(NotRun {
                        slug: held.slug().to_string(),
                        why: e.to_string(),
                    });
                    T0Result::default()
                })
        });
        Ran {
            id: self.id,
            dismissed: self.dismissed,
            playbook,
            result: result.unwrap_or_default(),
            not_run,
        }
    }
}

/// The playbook that serves `fp`, if one does; an error when it cannot be run whole.
fn open(library: &Library, fp: &Fingerprint) -> Result<Option<Held>, NotRun> {
    let (layer, subject, reason) = (fp.layer(), fp.subject(), fp.reason_code());
    let why = match library.open(layer, subject, reason) {
        Opened::NoPlaybook => return Ok(None),
        Opened::Loaded(held) if held.causes.len() <= MAX_CAUSES => return Ok(Some(held)),
        Opened::Loaded(held) => {
            let n = held.causes.len();
            format!("{n} causes, a record takes {MAX_CAUSES}")
        }
        Opened::Refused(why) => why.to_string(),
    };
    let entry = library.find(layer, subject, reason);
    Err(NotRun {
        slug: entry.map(|e| e.slug.clone()).unwrap_or_default(),
        why,
    })
}

#[cfg(test)]
mod tests {
    //! T0 behind the observer is `tests/heal_observer.rs`'s.
    use super::*;
    use crate::daemon::dashboard::{ApiConfig, DashboardState};
    use crate::daemon::heal::incident::{Closing, Mark, Occurrence};
    use crate::daemon::DaemonLayout;
    use std::future::{poll_fn, Future};
    use std::path::Path;
    use std::sync::{mpsc, RwLock};
    use std::task::Poll;
    use std::time::Instant;

    /// A node whose playbook for `kb · verify_failed` has `causes` causes, the first satisfied.
    fn node(root: &Path, causes: usize) -> Arc<ApiState> {
        let mut text = String::from(
            "### Checks\n\n```toml\nschema = 1\n[match]\nlayer = 0\nsubject = \"kb\"\n\
             reason = \"verify_failed\"\n[[check]]\nid = \"seen\"\n\
             test = { p = \"incident_count_at_least\", n = 1 }\n[[check]]\nid = \"never\"\n\
             test = { p = \"incident_count_at_least\", n = 1000 }\n",
        );
        for n in 0..causes {
            let when = if n == 0 { "seen" } else { "never" };
            text += &format!(
                "[[cause]]\nid = \"c{n}\"\nwhen = [\"{when}\"]\n\
                 action = {{ action = \"advise\", text = \"x\" }}\n"
            );
        }
        let dir = root.join("current").join(playbook::PLAYBOOKS);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("repair-kb-verify-failed.md"), text + "```\n").unwrap();
        let layout = DaemonLayout {
            root: root.to_path_buf(),
            etc: root.join("etc"),
        };
        let mut cfg = ApiConfig::new(layout, false);
        cfg.persist_auth = false;
        ApiState::new(Arc::new(RwLock::new(DashboardState::new("t"))), cfg)
    }

    /// One occurrence, and the incident it opened or bumped.
    fn occur(api: &ApiState) -> IncidentId {
        occurs(api, ("kb", "verify_failed"), 1)
    }

    fn occurs(api: &ApiState, (subject, reason): (&str, &str), times: u64) -> IncidentId {
        let fp = Fingerprint::of(subject, reason).unwrap();
        let mut occurrence = Occurrence::once(Mark::now(1));
        occurrence.times = times;
        let table = Table::of(api);
        let mut table = table.lock();
        table.observe(fp.clone(), occurrence).unwrap();
        let id = table.find(&fp).unwrap().id().clone();
        id
    }

    fn dismiss(api: &ApiState, id: &IncidentId) {
        let table = Table::of(api);
        let mut table = table.lock();
        table.close(id, Closing::Dismissed, Mark::now(1)).unwrap();
    }

    /// Holds the dashboard's lock until it is dropped, or for a minute: the start scan, which asks
    /// it for the release, stands as a read of a card that does not answer.
    struct Stall(
        Option<mpsc::Sender<()>>,
        Option<std::thread::JoinHandle<()>>,
    );

    impl Stall {
        fn of(api: &Arc<ApiState>) -> Stall {
            let api = Arc::clone(api);
            let ((end, ended), (held, holds)) = (mpsc::channel(), mpsc::channel());
            let thread = std::thread::spawn(move || {
                let _dash = api.dash.write().unwrap();
                held.send(()).unwrap();
                let _ = ended.recv_timeout(Duration::from_secs(60));
            });
            holds.recv().unwrap();
            Stall(Some(end), Some(thread))
        }
    }

    impl Drop for Stall {
        fn drop(&mut self) {
            drop(self.0.take());
            self.1.take().unwrap().join().unwrap();
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        let mut rt = tokio::runtime::Builder::new_current_thread();
        rt.enable_all().build().unwrap()
    }

    #[test]
    fn a_read_that_does_not_end_holds_up_neither_the_observer_nor_the_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let api = node(tmp.path(), 2);
        let scanned = || api.ext::<Arc<Library>>().is_some();
        let stall = Stall::of(&api);
        let mut t0 = T0::of(&api);
        assert!(!scanned() && api.ext::<settings::Handle>().is_none());
        t0.wait = Duration::from_millis(50);
        let id = occur(&api);
        let once = occurs(&api, ("fabric", "store_full"), 1);
        let rt = runtime();
        rt.block_on(t0.run(&api, &mut vec![id.clone(), once.clone()]));
        assert!(!scanned(), "it went on while the read stands");
        // one at a time: what changes now is put off, not waited for
        t0.wait = Duration::from_secs(600);
        occurs(&api, ("kb", "verify_failed"), 1000);
        let other = occurs(&api, ("identity", "no_identity"), 1);
        rt.block_on(async {
            let mut changed = vec![id.clone(), other.clone()];
            let run = t0.run(&api, &mut changed);
            let run = tokio::time::timeout(Duration::from_secs(10), run).await;
            run.expect("the second is not waited for");
        });
        assert!(!scanned());
        // the daemon's exit drops its runtime
        let (gone, is_gone) = mpsc::channel();
        std::thread::spawn(move || {
            drop(rt);
            gone.send(()).unwrap();
        });
        let exited = is_gone.recv_timeout(Duration::from_secs(20));
        exited.expect("the exit does not wait for it");
        assert!(!scanned());
        let rt = runtime();
        dismiss(&api, &other);
        drop(stall);
        // its result is taken by a later read, then what was put off is evaluated
        let mut changed = Vec::new();
        let end = Instant::now() + Duration::from_secs(20);
        while changed.is_empty() {
            assert!(Instant::now() < end, "the late result is taken");
            std::thread::sleep(Duration::from_millis(5));
            rt.block_on(t0.run(&api, &mut changed));
        }
        assert_eq!(changed, std::slice::from_ref(&id), "one frame");
        let table = Table::of(&api);
        let table = table.lock();
        let i = table.get(&id).unwrap();
        // both causes hold at a count of 1001: no diagnosis is left of the late run's
        assert!(i.ruled_out().is_empty() && i.diagnosis().is_none(), "{i:?}");
        assert!(i.checks().len() == 2 && unable_to_diagnose(i));
        assert!(table.get(&once).unwrap().evidence_hash().is_some());
        // dismissed before its turn came: as the person saw it
        assert!(table.get(&other).unwrap().evidence_hash().is_none());
        assert_eq!(library(&api).held(), 1);
    }

    #[tokio::test]
    async fn the_start_scan_is_made_with_nothing_to_evaluate_and_not_waited_for() {
        let tmp = tempfile::tempdir().unwrap();
        let api = node(tmp.path(), 1);
        let stall = Stall::of(&api);
        let mut t0 = T0::of(&api);
        let mut nothing = Vec::new();
        let run = tokio::time::timeout(Duration::from_secs(1), t0.run(&api, &mut nothing));
        run.await.expect("not waited for");
        assert!(api.ext::<Arc<Library>>().is_none());
        drop(stall);
        let end = Instant::now() + Duration::from_secs(20);
        let library = loop {
            if let Some(library) = api.ext::<Arc<Library>>() {
                break library;
            }
            assert!(Instant::now() < end, "the first read begins it");
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!((library.entries().len(), library.held()), (1, 0));
    }

    #[tokio::test]
    async fn a_dismissed_one_that_recurs_holds_no_playbook_and_a_refused_one_is_said_once() {
        for (causes, lines) in [(1, 0), (MAX_CAUSES + 1, 1)] {
            let tmp = tempfile::tempdir().unwrap();
            let api = node(tmp.path(), causes);
            let mut t0 = T0::of(&api);
            for n in 0..4 {
                let id = occur(&api);
                t0.run(&api, &mut vec![id.clone()]).await;
                if n == 0 {
                    dismiss(&api, &id);
                    t0.run(&api, &mut Vec::new()).await;
                }
                let table = Table::of(&api);
                let table = table.lock();
                let i = table.get(&id).unwrap();
                // §14.2: the cause is the one the person saw
                assert!(!i.is_open() && i.count() == n + 1, "{i:?}");
                assert_eq!(i.diagnosis().is_some(), lines == 0);
                assert_eq!((t0.said.len(), library(&api).held()), (lines, 0), "{n}");
            }
        }
    }

    #[tokio::test]
    async fn a_playbook_with_more_causes_than_a_record_takes_is_not_run_at_all() {
        for (causes, diagnosed) in [(MAX_CAUSES, true), (MAX_CAUSES + 1, false)] {
            let tmp = tempfile::tempdir().unwrap();
            let api = node(tmp.path(), causes);
            assert!(library(&api).entries()[0].is_loaded(), "{causes} parse");
            let mut t0 = T0::of(&api);
            let id = occur(&api);
            t0.run(&api, &mut vec![id.clone()]).await;
            let table = Table::of(&api);
            let table = table.lock();
            let i = table.get(&id).unwrap();
            assert_eq!(i.diagnosis().is_some(), diagnosed, "{causes}");
            assert_eq!(i.checks().is_empty(), !diagnosed);
            assert_eq!(unable_to_diagnose(i), !diagnosed);
        }
    }

    #[tokio::test]
    async fn one_closed_while_it_is_evaluated_keeps_what_the_person_saw() {
        // one poll starts the evaluation on its own thread; it is over before that poll returns only on
        // a stalled box: try again
        for _ in 0..50 {
            let tmp = tempfile::tempdir().unwrap();
            let api = node(tmp.path(), 1);
            let mut t0 = T0::of(&api);
            let id = occur(&api);
            let mut changed = vec![id.clone()];
            let mut run = Box::pin(t0.run(&api, &mut changed));
            let first = poll_fn(|cx| Poll::Ready(run.as_mut().poll(cx))).await;
            if first.is_ready() {
                continue;
            }
            dismiss(&api, &id);
            run.await;
            let table = Table::of(&api);
            {
                let table = table.lock();
                let i = table.get(&id).unwrap();
                assert!(i.diagnosis().is_none() && i.checks().is_empty(), "{i:?}");
            }
            assert_eq!(library(&api).held(), 0, "nor is its playbook held");
            // its recurrence is evaluated: a cause where the person saw none opens it again
            occur(&api);
            t0.run(&api, &mut vec![id.clone()]).await;
            let table = table.lock();
            assert!(table.get(&id).unwrap().is_open());
            return;
        }
        panic!("every evaluation was over at once");
    }
}
