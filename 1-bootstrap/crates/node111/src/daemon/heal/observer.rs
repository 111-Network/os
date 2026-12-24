//! Layer 9 (§3.1 the first, second and fourth sources, rules 1 to 4; §3.4 rules 2 and 3 and the
//! `child_exit` row; §3.6; §4.1 rule 2; §5.1 "never on a timer"): the observer. Row D10 fills the
//! children and their exits. To come in this file: D11 (rows, health and the `incident` frame), D13
//! (the two T0 calls), D16 (the open incidents at start), D18 (Layer 8's sources and the degraded
//! modes), D25 (a `repair` withdrawn when its incident closes) and D38 (the stored fixes listed
//! once at an incident's open).
//!
//! **Where it runs.** One task in `111d` ([`spawn`]), started once the supervisor's children exist
//! and ended before anything of the daemon is stopped ([`Observer::stop`], before
//! `layer6.shutdown()`). It holds the incidents of row D6's table in memory ([`Table`], in
//! `ApiState` ext for the rows that read or fold into it); nothing is written before row D15.
//!
//! **What wakes it** (§3.1), each a channel another task already feeds:
//! - every supervised child's state watch and exit watch (`ChildControl::state_watch`, `exits`);
//! - the two generation watches (rule 4): `Supervised` (the agent, the model, rnsd, meshmud and the
//!   presence reader) and `Components` (each enabled component's runner child). On a change the two
//!   control lists are read again: a new child's watches are awaited, a child that left is read one
//!   last time first;
//! - the `EventBus`, a wake-up only: no frame is looked at. What queued behind the one that woke
//!   it, or a lag past the ring, is skipped ([`tokio::sync::broadcast::Receiver::resubscribe`]) and
//!   the typed state read once; the ring is never replayed (rule 2);
//! - its own one-shot recovery windows, below.
//!
//! Every wake runs the one [`Watch::read`], which compares levels (the last `seq` counted, the
//! state now) and so needs no transition: a coalesced watch loses nothing. Netlink and the battery
//! are no sources (§3.1 rule 4, §3.6; §24 D27, D37), and there is no heartbeat of its own.
//!
//! **What opens** (§3.4 rules 2 and 3). An exit whose facts read `requested: false` opens or bumps
//! `(the child's service layer, its service id or component id, child_exit)`, with `exit` evidence
//! and the rise of `ExitFacts.seq` as its occurrences (§3.2): the model child's subject is `model`,
//! both Meshtastic children's `meshtastic`. A requested exit (a stop, a restart, a disable, a held
//! runner) opens and counts nothing: when it is the newest of several unread exits, a crash beneath
//! it goes uncounted; when a crash is the newest, the requested ones beneath it are counted, as
//! `seq` alone cannot tell them. A child's `Degraded` is a state of its open incident (severity
//! `error`), never a second fingerprint.
//!
//! **What closes** (§3.4 rule 3). The child whose exit holds an incident open closes it
//! `self_recovered` once it has held `Running` for the supervisor's own `crash_loop_window_secs`:
//! one `tokio::time::sleep` armed at `Running` and dropped at the next state or exit. Where two
//! children share a subject (meshmud and the presence reader) each one that failed must hold its
//! own window. An open incident always has such a child while one is on the list: when the failed
//! child was replaced (a swap, a component enabled again) the first child of that subject takes its
//! place; with none on the list it stays open.
//!
//! **The daemon's own stop opens nothing** (§3.4 rule 2). A service manager can signal the whole
//! control group (systemd's default, a unit without `KillMode=mixed`) and Ctrl-C signals the whole
//! process group, so a child can exit before `111d` has set its stop flag, and its facts read
//! `requested: false`. The task therefore polls the daemon's stop signal before every other source
//! and ends at it: an exit found in the same wake as the stop, or after it, is dropped. On a loaded
//! box a child can be reaped before `111d` has been run to take its own signal, so an unrequested
//! exit a stop signal explains (a SIGTERM or SIGINT death, or code 0 from a child that handles
//! them) waits for what the supervisor does next. It is counted at the first wake after the
//! supervisor went on (the respawn, or `Degraded`), and dropped like a requested one when the child
//! was stopped or left the list instead: a component's runner stops its child as soon as rnsd, dead
//! of the same signal, leaves `Running`. While it waits it keeps its subject's incident open. Any
//! other exit is counted at once, a non-zero code from a child that takes SIGTERM for a failure
//! included.

use super::incident::{
    Closing, Fingerprint, IncidentId, Incidents, Mark, NewEvidence, Observed, Occurrence,
};
use super::vocab::CHILD_EXIT;
use crate::daemon::components::Components;
use crate::daemon::dashboard::api_v1::events::Frame;
use crate::daemon::dashboard::ApiState;
use crate::daemon::services::Supervised;
use crate::daemon::supervise::{BackoffPolicy, ChildControl, ChildState, ExitFacts};
use std::future::{pending, ready, Future};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, Sleep};

/// The incidents `111d` holds in memory (§4.1 rule 2), shared: one table per daemon, in `ApiState`
/// ext. The lock is held for a few field updates, never across an await.
#[derive(Clone, Default)]
pub struct Table(Arc<Mutex<Incidents>>);

impl Table {
    /// The daemon's table, put into `api` ext by its first caller.
    pub fn of(api: &ApiState) -> Table {
        api.ext_or_insert_with(Table::default)
    }

    /// The incidents.
    pub fn lock(&self) -> MutexGuard<'_, Incidents> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The daemon tick an incident's marks carry (§3.5; never wall clock).
pub type Tick = Arc<dyn Fn() -> u64 + Send + Sync>;

/// How long a child holds `Running` before its incident closes (§3.4): the supervisor's own
/// crash-loop window, never a new constant.
fn recovery_window() -> Duration {
    Duration::from_secs(BackoffPolicy::default().crash_loop_window_secs)
}

/// The running observer: one task (module doc). Dropping the handle ends it too.
#[must_use = "dropping the handle stops the observer"]
#[derive(Debug)]
pub struct Observer {
    task: JoinHandle<()>,
}

impl Observer {
    /// End the task and wait for it to be gone: nothing opens, bumps or closes after this returns.
    /// The daemon calls it before it stops anything (§3.4 rule 2).
    pub async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Start the observer (§3.1): called once, from `daemon/mod.rs`, once `Arc<Supervised>` and
/// `Components` are in `api` ext. `stopping` resolves at the daemon's stop signal and ends the task
/// before any exit seen with it (module doc). The task holds `api` weakly.
pub fn spawn(
    api: &Arc<ApiState>,
    tick: Tick,
    stopping: impl Future<Output = ()> + Send + 'static,
) -> Observer {
    spawn_with_window(api, tick, stopping, recovery_window())
}

/// [`spawn`] with the recovery window given (the tests shorten it).
pub fn spawn_with_window(
    api: &Arc<ApiState>,
    tick: Tick,
    stopping: impl Future<Output = ()> + Send + 'static,
    window: Duration,
) -> Observer {
    let watch = Watch::new(Table::of(api), tick, window);
    let lists = Lists::of(api);
    let bus = api.events.subscribe(None).rx;
    let task = tokio::spawn(run(Arc::downgrade(api), watch, lists, bus, stopping));
    Observer { task }
}

/// The task: wait for any source, then one read (module doc).
async fn run(
    api: Weak<ApiState>,
    mut watch: Watch,
    mut lists: Lists,
    mut bus: broadcast::Receiver<Arc<Frame>>,
    stopping: impl Future<Output = ()>,
) {
    tokio::pin!(stopping);
    let mut first = true;
    loop {
        tokio::select! {
            // the stop signal before every source, so an exit seen with it is never read
            biased;
            () = &mut stopping => return,
            // the first read, at once: what happened before the task started
            () = ready(()), if first => first = false,
            () = lists.changed() => {}
            () = any_woken(&mut watch.children) => {}
            frame = bus.recv() => {
                if matches!(frame, Err(RecvError::Closed)) {
                    return;
                }
                if !bus.is_empty() {
                    bus = bus.resubscribe();
                }
            }
        }
        let Some(api) = api.upgrade() else { return };
        if lists.take_change() {
            watch.relist(controls(&api));
        }
        watch.read();
    }
}

// ---------------------------------------------------------------- the control lists (§3.1 rule 4)

/// The generations of the two control lists.
struct Lists {
    supervised: Option<watch::Receiver<u64>>,
    components: Option<watch::Receiver<u64>>,
    /// The lists changed, or were never read.
    stale: bool,
}

impl Lists {
    fn of(api: &ApiState) -> Lists {
        Lists {
            supervised: api.ext::<Arc<Supervised>>().map(|s| s.generation()),
            components: api.ext::<Components>().map(|c| c.generation()),
            stale: true,
        }
    }

    /// Resolves at the next change of either list.
    async fn changed(&mut self) {
        tokio::select! {
            () = sent(self.supervised.as_mut()) => {}
            () = sent(self.components.as_mut()) => {}
        }
        self.stale = true;
    }

    /// Whether the lists are to be read, marking both generations seen: read them after this.
    fn take_change(&mut self) -> bool {
        let mut stale = std::mem::take(&mut self.stale);
        for g in [&mut self.supervised, &mut self.components]
            .into_iter()
            .flatten()
        {
            stale |= g.has_changed().unwrap_or(false);
            g.borrow_and_update();
        }
        stale
    }
}

/// Every child on the two control lists under its `child_exit` fingerprint (§3.4: a service's by
/// its service id, a component runner's by its component id); a service with no such row in the
/// vocabulary has none.
fn controls(api: &ApiState) -> Vec<(Fingerprint, ChildControl)> {
    let mut out = Vec::new();
    if let Some(s) = api.ext::<Arc<Supervised>>() {
        out.extend(
            s.controls()
                .filter_map(|(id, c)| Some((Fingerprint::of(id.as_str(), CHILD_EXIT)?, c.clone()))),
        );
    }
    if let Some(cs) = api.ext::<Components>() {
        out.extend(
            cs.controls()
                .into_iter()
                .filter_map(|(id, c)| Some((Fingerprint::component(&id, CHILD_EXIT)?, c?))),
        );
    }
    out
}

/// The next value sent on `rx`; never without one, nor once its sender is gone (an ended
/// supervisor task: its last value was seen first).
async fn sent<T>(rx: Option<&mut watch::Receiver<T>>) {
    if let Some(rx) = rx {
        if rx.changed().await.is_ok() {
            return;
        }
    }
    pending().await
}

// ---------------------------------------------------------------- the children

/// What a new exit comes to (module doc, "The daemon's own stop").
enum Verdict {
    Count,
    /// Not known yet: it is read again at the next wake.
    Wait,
    Drop,
}

/// One supervised child, by its two watches.
struct Child {
    fp: Fingerprint,
    state: watch::Receiver<ChildState>,
    exits: watch::Receiver<ExitFacts>,
    /// The last exit counted (§3.2).
    seq: u64,
    /// The last exit found that a stop signal explains (module doc, "The daemon's own stop").
    waiting: u64,
    /// A state was sent, or an exit found, since its window was armed: the window is void.
    moved: bool,
    /// It holds its subject's open incident open until it has held `Running` for the window.
    failing: bool,
    /// Its `Degraded` is on the open incident (§3.4 rule 3).
    degraded: bool,
    /// The recovery window (§3.1 rule 3).
    window: Option<Pin<Box<Sleep>>>,
}

impl Child {
    fn new(
        fp: Fingerprint,
        state: watch::Receiver<ChildState>,
        exits: watch::Receiver<ExitFacts>,
    ) -> Child {
        Child {
            fp,
            state,
            exits,
            seq: 0,
            waiting: 0,
            moved: false,
            failing: false,
            degraded: false,
            window: None,
        }
    }

    /// Resolves at its next exit, its next state or the end of its window.
    async fn woken(&mut self) {
        let window = async {
            match self.window.as_mut() {
                Some(sleep) => sleep.await,
                None => pending().await,
            }
        };
        tokio::select! {
            () = sent(Some(&mut self.exits)) => {}
            () = sent(Some(&mut self.state)) => self.moved = true,
            () = window => {}
        }
    }

    /// Count the exits not counted yet (§3.4 rule 2); an unrequested newest one opens or bumps the
    /// child's incident. With no id to mint (`incident.rs`) nothing is counted and the next wake
    /// tries again. `state` is the child's now, `listed` whether it is still on its control list.
    fn count_exits(&mut self, state: ChildState, listed: bool, table: &mut Incidents, tick: &Tick) {
        let facts = *self.exits.borrow_and_update();
        if facts.seq <= self.seq {
            return;
        }
        self.moved = true;
        let verdict = self.verdict(&facts, state, listed);
        if matches!(verdict, Verdict::Wait) {
            return;
        }
        if matches!(verdict, Verdict::Count) {
            let occurrence = Occurrence {
                at: Mark::now(tick()),
                times: facts.seq - self.seq,
                evidence: vec![NewEvidence::exit(&self.fp, &facts)],
            };
            match table.observe(self.fp.clone(), occurrence) {
                Ok(Observed::Opened(_) | Observed::Bumped(_) | Observed::Reopened(_)) => {
                    self.failing = true;
                }
                // still closed: there is nothing to recover
                Ok(Observed::Dismissed(_) | Observed::Overflow) => {}
                Err(e) => {
                    eprintln!(
                        "111 heal: an exit of {} not recorded: {e}",
                        self.fp.subject()
                    );
                    return;
                }
            }
        }
        self.seq = facts.seq;
    }

    /// Whether the newest exit, not counted yet, is a failure (module doc). One a stop signal
    /// explains may be the daemon's own stop until the supervisor went on from it; a `Running` read
    /// with it for the first time may be the one before it.
    fn verdict(&mut self, facts: &ExitFacts, state: ChildState, listed: bool) -> Verdict {
        if facts.requested {
            return Verdict::Drop;
        }
        let stopped =
            facts.code == Some(0) || matches!(facts.signal, Some(libc::SIGTERM | libc::SIGINT));
        if !stopped {
            return Verdict::Count;
        }
        let found = std::mem::replace(&mut self.waiting, facts.seq) != facts.seq;
        match state {
            ChildState::Degraded => Verdict::Count,
            ChildState::Running if !found => Verdict::Count,
            ChildState::Running | ChildState::Backoff if listed => Verdict::Wait,
            ChildState::Running | ChildState::Backoff | ChildState::Stopped => Verdict::Drop,
        }
    }

    /// It holds its subject's incident open: it failed, or an exit of it waits.
    fn holds(&self) -> bool {
        self.failing || self.waiting > self.seq
    }

    /// The state now.
    fn state_now(&mut self) -> ChildState {
        self.moved |= self.state.has_changed().unwrap_or(false);
        *self.state.borrow_and_update()
    }
}

/// Resolves when any child wakes ([`Child::woken`]); never with none.
async fn any_woken(children: &mut [Child]) {
    if children.is_empty() {
        return pending().await;
    }
    let wakes = children.iter_mut().map(|c| Box::pin(c.woken()));
    futures_util::future::select_all(wakes).await;
}

/// The children observed and the table their exits go to.
struct Watch {
    children: Vec<Child>,
    table: Table,
    tick: Tick,
    window: Duration,
    #[cfg(test)]
    reads: Arc<std::sync::atomic::AtomicU64>,
}

impl Watch {
    fn new(table: Table, tick: Tick, window: Duration) -> Watch {
        Watch {
            children: Vec::new(),
            table,
            tick,
            window,
            #[cfg(test)]
            reads: Arc::default(),
        }
    }

    /// Take the control lists as they are now (§3.1 rule 4): a child already observed keeps what is
    /// known of it, a new one starts at `seq` 0 (so its earlier exits count), and one that left has
    /// its last exits read.
    fn relist(&mut self, listed: Vec<(Fingerprint, ChildControl)>) {
        let mut before = std::mem::take(&mut self.children);
        for (fp, control) in listed {
            let state = control.state_watch();
            let known = before.iter().position(|c| c.state.same_channel(&state));
            self.children.push(match known {
                Some(i) => before.swap_remove(i),
                None => Child::new(fp, state, control.exits()),
            });
        }
        let mut table = self.table.lock();
        for mut left in before {
            let state = left.state_now();
            left.count_exits(state, false, &mut table, &self.tick);
        }
    }

    /// The one read of the typed state (module doc). Every child's exits are counted before any
    /// window is weighed, so a crash of one of two children under a subject is known when the
    /// other's window ends.
    fn read(&mut self) {
        #[cfg(test)]
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let shared = self.table.clone();
        let mut table = shared.lock();
        // the state before the exits: the supervisor publishes an exit before the state it leads
        // to (§3.2), so the exits read here are never older than the state
        let states: Vec<ChildState> = self
            .children
            .iter_mut()
            .map(|c| {
                let state = c.state_now();
                c.count_exits(state, true, &mut table, &self.tick);
                state
            })
            .collect();
        for (i, state) in states.into_iter().enumerate() {
            self.settle(i, state, &mut table);
        }
    }

    /// Child `i` in `state` against its subject's incident: `Degraded` marked, the window armed at
    /// `Running`, the incident closed when it ended (module doc, "What closes").
    fn settle(&mut self, i: usize, state: ChildState, table: &mut Incidents) {
        let c = &mut self.children[i];
        if std::mem::take(&mut c.moved) || state != ChildState::Running {
            c.window = None;
        }
        let Some(id) = open_id(table, &self.children[i].fp) else {
            // closed by its own window or by a person, or never opened
            let c = &mut self.children[i];
            (c.failing, c.degraded, c.window) = (false, false, None);
            return;
        };
        if !self.held_beside(i) {
            // the child that failed left the list: this one stands in for it
            self.children[i].failing = true;
        }
        let c = &mut self.children[i];
        if !c.failing {
            return;
        }
        if state != ChildState::Degraded {
            c.degraded = false;
        } else if !c.degraded {
            c.degraded = table.mark_degraded(&id).is_ok();
        }
        if state != ChildState::Running {
            return;
        }
        let ends = c
            .window
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(self.window)))
            .deadline();
        if Instant::now() < ends {
            return;
        }
        (c.failing, c.window) = (false, None);
        if !self.held_beside(i) {
            // open: read under this lock
            let _ = table.close(&id, Closing::SelfRecovered, Mark::now((self.tick)()));
        }
    }

    /// A child under `i`'s fingerprint, itself included, holds the incident open.
    fn held_beside(&self, i: usize) -> bool {
        let fp = &self.children[i].fp;
        self.children.iter().any(|c| c.holds() && c.fp == *fp)
    }
}

fn open_id(table: &Incidents, fp: &Fingerprint) -> Option<IncidentId> {
    table
        .find(fp)
        .filter(|i| i.is_open())
        .map(|i| i.id().clone())
}

#[cfg(test)]
mod tests {
    //! Driven through raw state and exit channels, so an order of events is exact; the real
    //! children are `tests/heal_observer.rs`'s.
    use super::*;
    use crate::daemon::dashboard::api_v1::events::RING;
    use crate::daemon::dashboard::{ApiConfig, DashboardState};
    use crate::daemon::heal::incident::{IncidentState, Outcome, Severity};
    use crate::daemon::DaemonLayout;
    use std::sync::atomic::Ordering;
    use std::sync::RwLock;

    /// A window no test waits out, and one over after [`over`].
    const LONG: Duration = Duration::from_secs(600);
    const SHORT: Duration = Duration::from_millis(10);
    const TERM: Option<i32> = Some(libc::SIGTERM);

    async fn over() {
        tokio::time::sleep(2 * SHORT).await;
    }

    /// The supervisor's side of one child.
    struct Stub {
        state: watch::Sender<ChildState>,
        exits: watch::Sender<ExitFacts>,
    }

    impl Stub {
        fn exit(&self, requested: bool) {
            self.exits.send_modify(|f| {
                *f = ExitFacts {
                    seq: f.seq + 1,
                    code: None,
                    signal: Some(if requested { 15 } else { 9 }),
                    requested,
                    restarts_in_window: if requested {
                        0
                    } else {
                        f.restarts_in_window + 1
                    },
                };
            });
        }

        /// An unrequested exit with this code or signal.
        fn died(&self, code: Option<i32>, signal: Option<i32>) {
            self.exits.send_modify(|f| {
                *f = ExitFacts {
                    seq: f.seq + 1,
                    code,
                    signal,
                    restarts_in_window: 1,
                    ..ExitFacts::default()
                };
            });
        }

        fn state(&self, s: ChildState) {
            self.state.send_replace(s);
        }
    }

    fn child(subject: &str) -> (Stub, Child) {
        let (state, state_rx) = watch::channel(ChildState::Running);
        let (exits, exits_rx) = watch::channel(ExitFacts::default());
        let fp = Fingerprint::of(subject, CHILD_EXIT).unwrap();
        (Stub { state, exits }, Child::new(fp, state_rx, exits_rx))
    }

    fn watching(window: Duration, children: Vec<Child>) -> Watch {
        let mut w = Watch::new(Table::default(), Arc::new(|| 7), window);
        w.children = children;
        w.read();
        w
    }

    /// `(count, severity, state, outcome)` of the subject's incident.
    fn seen(w: &Watch, subject: &str) -> Option<(u64, Severity, IncidentState, Outcome)> {
        let table = w.table.lock();
        let i = table.find(&Fingerprint::of(subject, CHILD_EXIT).unwrap())?;
        Some((i.count(), i.severity(), i.state(), i.outcome()))
    }

    const OPEN: (IncidentState, Outcome) = (IncidentState::Open, Outcome::Open);
    const RECOVERED: (IncidentState, Outcome) = (IncidentState::Closed, Outcome::SelfRecovered);

    fn open(count: u64, s: Severity) -> Option<(u64, Severity, IncidentState, Outcome)> {
        Some((count, s, OPEN.0, OPEN.1))
    }

    fn recovered(count: u64, s: Severity) -> Option<(u64, Severity, IncidentState, Outcome)> {
        Some((count, s, RECOVERED.0, RECOVERED.1))
    }

    #[test]
    fn the_window_is_the_supervisors_own() {
        assert_eq!(recovery_window(), Duration::from_secs(60));
    }

    #[tokio::test]
    async fn exits_a_sleeping_observer_missed_are_counted_from_seq_under_one_incident() {
        let (stub, c) = child("agent");
        let mut w = watching(LONG, vec![c]);
        assert_eq!(seen(&w, "agent"), None);
        // five exits and the `Degraded` they lead to, seen in one read
        for _ in 0..5 {
            stub.exit(false);
        }
        stub.state(ChildState::Degraded);
        w.read();
        assert_eq!(seen(&w, "agent"), open(5, Severity::Error));
        assert!(w.children[0].window.is_none(), "no timer while it is down");
        // the same facts read again count nothing
        w.read();
        assert_eq!(seen(&w, "agent"), open(5, Severity::Error));
        let table = w.table.lock();
        assert_eq!(table.len(), 1, "a state of the incident, no second one");
        let i = table.iter().next().unwrap();
        assert_eq!(i.last().tick(), 7);
        assert_eq!(i.evidence().len(), 1);
        assert_eq!(i.evidence()[0].excerpt(), "signal 9; restarts in window: 5");
    }

    #[tokio::test]
    async fn a_requested_exit_opens_and_counts_nothing() {
        let (stub, c) = child("transport");
        let mut w = watching(LONG, vec![c]);
        stub.exit(true);
        stub.state(ChildState::Stopped);
        w.read();
        assert_eq!(seen(&w, "transport"), None);
        assert!(w.children[0].window.is_none(), "nothing armed");
        stub.exit(false);
        w.read();
        stub.exit(true);
        w.read();
        assert_eq!(
            seen(&w, "transport"),
            open(1, Severity::Warning),
            "neither the one before nor the one after is counted"
        );
    }

    #[tokio::test]
    async fn the_window_is_armed_at_running_and_dropped_by_any_exit_or_state() {
        let (stub, c) = child("model");
        let mut w = watching(LONG, vec![c]);
        assert!(w.children[0].window.is_none(), "no incident, no timer");
        stub.exit(false);
        stub.state(ChildState::Backoff);
        w.read();
        assert!(w.children[0].window.is_none(), "not running, no timer");
        stub.state(ChildState::Running);
        w.read();
        let armed = |w: &Watch| w.children[0].window.as_ref().map(|s| s.deadline());
        let first = armed(&w).expect("armed at Running");
        // a wake that brings nothing leaves it alone
        w.read();
        assert_eq!(armed(&w), Some(first));
        // a requested restart: a fresh child holds a fresh window
        tokio::time::sleep(Duration::from_millis(5)).await;
        stub.exit(true);
        w.read();
        let second = armed(&w).expect("armed again");
        assert!(second > first);
        // the same state sent again is a new spawn
        tokio::time::sleep(Duration::from_millis(5)).await;
        stub.state(ChildState::Running);
        w.read();
        assert!(armed(&w).unwrap() > second);
        stub.state(ChildState::Backoff);
        w.read();
        assert!(armed(&w).is_none(), "dropped at the reverse transition");
        assert_eq!(seen(&w, "model"), open(1, Severity::Warning));
    }

    #[tokio::test]
    async fn an_exit_read_with_the_windows_end_keeps_the_incident_open() {
        let (stub, c) = child("agent");
        let mut w = watching(SHORT, vec![c]);
        stub.exit(false);
        w.read();
        over().await;
        // the window is over and the child exited again, both unread
        stub.exit(false);
        w.window = LONG;
        w.read();
        assert_eq!(seen(&w, "agent"), open(2, Severity::Warning));
        // the respawn, held for a whole window
        stub.state(ChildState::Running);
        w.window = SHORT;
        w.read();
        over().await;
        w.read();
        assert_eq!(seen(&w, "agent"), recovered(2, Severity::Warning));
        assert!(!w.children[0].failing && w.children[0].window.is_none());
        // a recurrence re-opens the same record
        stub.exit(false);
        w.window = LONG;
        w.read();
        assert_eq!(seen(&w, "agent"), open(3, Severity::Warning));
        assert_eq!(w.table.lock().len(), 1);
    }

    #[tokio::test]
    async fn two_children_of_one_service_each_hold_their_own_window() {
        let ((mud, a), (reader, b)) = (child("meshtastic"), child("meshtastic"));
        let mut w = watching(SHORT, vec![a, b]);
        mud.exit(false);
        w.read();
        assert!(w.children[1].window.is_none(), "the reader did not fail");
        reader.exit(false);
        w.window = LONG;
        w.read();
        over().await;
        w.read();
        // meshmud held its window, the reader has not yet
        assert!(!w.children[0].failing && w.children[1].failing);
        assert_eq!(seen(&w, "meshtastic"), open(2, Severity::Warning));
        reader.state(ChildState::Running);
        w.window = SHORT;
        w.read();
        over().await;
        w.read();
        assert_eq!(seen(&w, "meshtastic"), recovered(2, Severity::Warning));
    }

    #[tokio::test]
    async fn a_child_that_replaces_the_failed_one_closes_its_incident() {
        let (stub, c) = child("agent");
        let mut w = watching(LONG, vec![c]);
        stub.exit(false);
        stub.state(ChildState::Degraded);
        w.read();
        // it left the list: its incident stays open with no child to hold it
        w.children.clear();
        w.read();
        assert_eq!(seen(&w, "agent"), open(1, Severity::Error));
        let (new, c) = child("agent");
        w.children.push(c);
        w.read();
        assert!(w.children[0].failing && w.children[0].window.is_some());
        new.state(ChildState::Running);
        w.window = SHORT;
        w.read();
        over().await;
        w.read();
        assert_eq!(seen(&w, "agent"), recovered(1, Severity::Error));
    }

    #[tokio::test]
    async fn a_child_that_leaves_the_list_is_read_a_last_time() {
        let (stub, c) = child("agent");
        let mut w = watching(LONG, vec![c]);
        // it crashed and was dropped before the observer ran again
        stub.exit(false);
        w.relist(Vec::new());
        w.read();
        assert!(w.children.is_empty());
        assert_eq!(seen(&w, "agent"), open(1, Severity::Warning));
    }

    #[tokio::test]
    async fn a_stop_signals_death_is_counted_once_the_supervisor_goes_on() {
        let (stub, c) = child("agent");
        let mut w = watching(LONG, vec![c]);
        // found between the exit and its `Backoff`, and again in the back-off: the daemon may be
        // on its way down
        stub.died(None, TERM);
        w.read();
        assert_eq!(seen(&w, "agent"), None);
        stub.state(ChildState::Backoff);
        w.read();
        w.read();
        assert_eq!(seen(&w, "agent"), None);
        // it respawned the child: someone else's signal
        stub.state(ChildState::Running);
        w.read();
        assert_eq!(seen(&w, "agent"), open(1, Severity::Warning));
        assert!(w.children[0].window.is_some());
        // a SIGKILL while one waits: both counted, at once
        stub.died(Some(0), None);
        stub.state(ChildState::Backoff);
        w.read();
        assert_eq!(seen(&w, "agent"), open(1, Severity::Warning));
        stub.died(None, Some(libc::SIGKILL));
        w.read();
        assert_eq!(seen(&w, "agent"), open(3, Severity::Warning));
        // the one that degrades it has no respawn to wait for
        stub.died(None, TERM);
        stub.state(ChildState::Degraded);
        w.read();
        assert_eq!(seen(&w, "agent"), open(4, Severity::Error));
    }

    /// The daemon's stop as a component sees it: the group's SIGTERM ended its child and rnsd, and
    /// its runner stopped the child in its back-off before `111d` took its own signal.
    #[tokio::test]
    async fn a_stop_signals_death_followed_by_a_stop_is_never_counted() {
        let (stub, c) = child("transport");
        let mut w = watching(LONG, vec![c]);
        stub.died(None, TERM);
        stub.state(ChildState::Backoff);
        w.read();
        stub.state(ChildState::Stopped);
        w.read();
        w.read();
        assert_eq!(seen(&w, "transport"), None, "stopped on the list");
        w.relist(Vec::new());
        assert_eq!(seen(&w, "transport"), None, "and off it");
        // off the list before it was read at all, in whatever state it was last
        for (last, code, signal) in [
            (ChildState::Running, None, TERM),
            (ChildState::Backoff, Some(0), None),
            (ChildState::Stopped, None, Some(libc::SIGINT)),
        ] {
            let (stub, c) = child("transport");
            let mut w = watching(LONG, vec![c]);
            stub.died(code, signal);
            stub.state(last);
            w.relist(Vec::new());
            assert_eq!(seen(&w, "transport"), None, "{last:?}");
        }
        // one the supervisor went on from is counted, although the child then left
        let (stub, c) = child("transport");
        let mut w = watching(LONG, vec![c]);
        stub.died(None, TERM);
        stub.state(ChildState::Backoff);
        w.read();
        stub.state(ChildState::Running);
        w.relist(Vec::new());
        assert_eq!(seen(&w, "transport"), open(1, Severity::Warning));
    }

    #[tokio::test]
    async fn a_waiting_exit_keeps_the_incident_open_past_a_windows_end() {
        let ((mud, a), (reader, b)) = (child("meshtastic"), child("meshtastic"));
        let mut w = watching(SHORT, vec![a, b]);
        mud.exit(false);
        w.read();
        over().await;
        // meshmud's window is over and it exited again, its `Backoff` not published yet
        mud.died(Some(0), None);
        w.window = LONG;
        w.read();
        assert_eq!(seen(&w, "meshtastic"), open(1, Severity::Warning));
        assert!(w.children[0].failing, "the exit voided its window");
        mud.state(ChildState::Backoff);
        w.read();
        // the respawn counts it
        mud.state(ChildState::Running);
        w.window = SHORT;
        w.read();
        assert_eq!(seen(&w, "meshtastic"), open(2, Severity::Warning));
        // its new window ends while the reader's exit waits in a back-off
        reader.died(None, TERM);
        reader.state(ChildState::Backoff);
        over().await;
        w.read();
        assert!(!w.children[0].failing, "meshmud held its window");
        assert_eq!(seen(&w, "meshtastic"), open(2, Severity::Warning));
        reader.state(ChildState::Running);
        w.read();
        over().await;
        w.read();
        assert_eq!(seen(&w, "meshtastic"), recovered(3, Severity::Warning));
    }

    #[tokio::test]
    async fn a_dismissed_incident_counts_on_and_arms_nothing() {
        let (stub, c) = child("agent");
        let mut w = watching(LONG, vec![c]);
        stub.exit(false);
        w.read();
        assert!(w.children[0].window.is_some());
        let id = w.table.lock().iter().next().unwrap().id().clone();
        w.table
            .lock()
            .close(&id, Closing::Dismissed, Mark::now(8))
            .unwrap();
        w.read();
        assert!(w.children[0].window.is_none(), "closed by a person");
        stub.exit(false);
        w.read();
        assert!(w.children[0].window.is_none() && !w.children[0].failing);
        assert_eq!(
            seen(&w, "agent"),
            Some((
                2,
                Severity::Warning,
                IncidentState::Closed,
                Outcome::Dismissed
            ))
        );
    }

    fn api(dir: &std::path::Path) -> Arc<ApiState> {
        let layout = DaemonLayout {
            root: dir.to_path_buf(),
            etc: dir.join("etc"),
        };
        let mut cfg = ApiConfig::new(layout, false);
        cfg.persist_auth = false;
        ApiState::new(Arc::new(RwLock::new(DashboardState::new("t"))), cfg)
    }

    async fn turns() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    /// One runtime thread, so nothing runs between two lines here but at an await.
    #[tokio::test]
    async fn an_exit_seen_with_the_daemons_stop_opens_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let api = api(dir.path());
        let (stub, c) = child("agent");
        let w = watching(LONG, vec![c]);
        let (table, lists) = (w.table.clone(), Lists::of(&api));
        let bus = api.events.subscribe(None).rx;
        let (stop, stopping) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(run(Arc::downgrade(&api), w, lists, bus, async {
            let _ = stopping.await;
        }));
        turns().await;
        // `systemctl stop`: the group's SIGTERM reached the child and `111d` before the task ran
        stub.exit(false);
        stub.state(ChildState::Backoff);
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the task ended")
            .unwrap();
        assert!(table.lock().is_empty(), "a graceful stop is no failure");
    }

    /// Rule 2: a burst or a lag is one read, never a replay; a frame is a wake-up, whatever it is.
    #[tokio::test]
    async fn a_lagged_bus_is_read_once_and_never_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let api = api(dir.path());
        let w = watching(LONG, Vec::new());
        let reads = Arc::clone(&w.reads);
        let (lists, bus) = (Lists::of(&api), api.events.subscribe(None).rx);
        let task = tokio::spawn(run(Arc::downgrade(&api), w, lists, bus, pending()));
        turns().await;
        let n = reads.load(Ordering::SeqCst);
        assert_eq!(n, 2, "the fixture's read and the task's first");
        let frame = serde_json::json!({"not": ["a", "status"]});
        for (burst, what) in [(1, "a frame"), (40, "a burst"), (3 * RING, "a lag")] {
            let before = reads.load(Ordering::SeqCst);
            for _ in 0..burst {
                api.events.publish("status", &frame);
            }
            turns().await;
            assert_eq!(reads.load(Ordering::SeqCst), before + 1, "{what}");
        }
        // idle: no wake of its own
        let before = reads.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(reads.load(Ordering::SeqCst), before);
        // the daemon's state gone, the task ends by itself
        drop(api);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the task ended")
            .unwrap();
    }

    #[tokio::test]
    async fn an_ended_supervisor_is_awaited_no_more() {
        let (stub, c) = child("agent");
        let mut w = watching(LONG, vec![c]);
        stub.exit(true);
        stub.state(ChildState::Stopped);
        drop(stub);
        // its last exit and its last state wake it, then nothing does
        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(5), any_woken(&mut w.children))
                .await
                .expect("the last values are seen");
        }
        tokio::time::timeout(Duration::from_millis(30), any_woken(&mut w.children))
            .await
            .expect_err("a closed watch never spins the loop");
        w.read();
        assert_eq!(seen(&w, "agent"), None);
    }
}
