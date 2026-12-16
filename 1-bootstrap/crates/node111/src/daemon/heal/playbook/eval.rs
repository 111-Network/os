//! Layer 9 (§5.1 T0; §6.2 the twelve predicates' reads, "Evaluating a predicate makes no
//! request", "A predicate reading something this node lacks evaluates false", the run-time rule
//! on log text; §7.3 rule 5; §24 C7, D21, D29): the T0 evaluator, filled by row D5.
//!
//! [`evaluate`] runs a parsed playbook (`grammar::Playbook`, row D4) over a [`Facts`]: row D13
//! implements it over the daemon's state (`heal::facts`), the fixtures implement it in tests
//! (`tests/fixtures/playbooks/facts.toml`). The [`Evaluation`] holds each check's value, each
//! cause's `checks_satisfied` per mille (§5.3: of its `when` checks, those that held) and whether
//! it is satisfied, and from those T0's [`Verdict`] (§5.1): exactly one satisfied cause is the
//! diagnosis, `by: t0`; several make T1's enum those causes; none make it the playbook's causes
//! plus `unknown` ([`Evaluation::t1_enum`]).
//!
//! **The reads (§6.2's table).** Each predicate reads one fact, through one [`Facts`] call:
//! `service_state` the child watch ([`Facts::child_state`]), `service_reason` the published row
//! ([`Facts::service_reason`]), `restarts_at_least` `ExitFacts.restarts_in_window` and `exit_is`
//! the last exit's code or signal ([`Facts::exit_facts`], §3.2), `incident_count_at_least` the
//! open incident's `count` ([`Facts::incident_count`]), `health_is` the health struct for
//! `daemon` ([`Facts::daemon_health`]) and the services probe's last answer for `agent`
//! ([`Facts::agent_probe`]: 200 reads `ok`, any other answer `error`; the agent's `degraded`
//! answers 200, so v1 reads no more, §24 C7, D29), `file_exists` one `metadata()` call
//! ([`Facts::file_exists`]), `log_contains` the sanitised tail of an own child
//! ([`Facts::log_tail`]; the literal matched as bytes over the last [`TAIL_LINES`] lines and of
//! those the last [`TAIL_BYTES`], `N/services/log.rs`; no regex), `disk_free_below` the fabric's
//! `statvfs` figure ([`Facts::disk_space`]), `unclean_exit` §3.3's marker
//! ([`Facts::unclean_exit`]), `component_enabled` `Components::status`
//! ([`Facts::component_enabled`]) and `release_at_least` the running release ([`Facts::release`]).
//! `"@subject"` resolves to the incident's subject (§6.2). **A predicate reading what this node
//! lacks evaluates false** (§6.2): a child this node does not supervise, a row it does not
//! publish, a component not installed, a root it does not have, no marker, no figure: every
//! `None` a [`Facts`] read returns. The combinators then apply as written (`not` of such a
//! predicate holds).
//!
//! **No request (§6.2, §24 D29).** Evaluating makes no request, opens no socket, spawns nothing
//! and reads nothing but through [`Facts`]: the state `111d` already holds, plus the two reads
//! that touch a file, [`Facts::file_exists`] (one `metadata()` call) and [`Facts::log_tail`] (the
//! tail read). Every leaf is evaluated once per run, in the playbook's order, with no short cut,
//! so a check's value never depends on the order of its operands; each leaf makes its one read,
//! but a child's tail is read at most once a run (§6.2 "one file tail"): the first
//! `log_contains` leaf on a child reads it and the later ones on that child match against the
//! same lines, so the file is read once and one run's checks rest on one snapshot of each log
//! (the run's tails are held on the stack, one slot a service, and dropped with the run). No
//! ring of past transitions is kept (§6.2): the evaluator holds nothing between runs, and T0 runs
//! when the incident opens and at each change of its `count` (row D13), never on a timer. The
//! one allocation is the result, two vectors sized to the playbook's checks and causes (row D5's
//! "never adds").
//!
//! **Log text alone files `advise` (§6.2, §7.3 rule 5, §24 D21).** Each check's value carries
//! whether a leaf that is not `log_contains` stands in its witness: the leaves its value rests
//! on (`all` that holds, every operand; `all` that fails, any failing one; `any` that holds, any
//! holding one; `any` that fails, every operand; `not`, its operand's). A satisfied cause none of
//! whose `when` checks has such a leaf in its witness was satisfied by `log_contains` leaves
//! alone ([`CauseValue::log_only`]): it files `advise` only when its action is one that needs a
//! check that is not `log_contains` (`Action::needs_a_non_log_check`: every action but `advise`
//! and `escalate`, the grammar's own `log_only` rule, row D4). A cause whose checks are not all
//! satisfied files `advise` only (§5.1, T1's `model_only`). [`Evaluation::files`] says which.

use crate::calver::Calver;
use crate::daemon::heal::action::{Action, Ref, ServiceRow, SubjectField, Supervised};
use crate::daemon::heal::incident::{self, T0Result};
use crate::daemon::heal::playbook::grammar::{
    Cause, ChildStateIs, Exit, FileRoot, Health, HealthOf, Playbook, Predicate, Severity,
    UNKNOWN_CAUSE,
};
use crate::daemon::heal::playbook::Held;
use crate::daemon::health::HealthStatus;
use crate::daemon::services::{Probe, ServiceId};
use crate::daemon::supervise::{ChildState, ExitFacts};
use mesh111::store::DiskSpace;
use std::borrow::Cow;

/// The lines of the sanitised tail `log_contains` reads, the newest (§6.2; the log route's
/// default, `N/services/log.rs` `DEFAULT_LINES`).
pub const TAIL_LINES: usize = 100;
/// The bytes of those lines `log_contains` reads, the newest, each line counted with its
/// newline (§6.2): a line the bound cuts is read from the cut on.
pub const TAIL_BYTES: usize = 8 * 1024;
/// `checks_satisfied` of a cause whose checks all held (§5.3, per mille).
pub const PER_MILLE: u16 = 1000;

// ---------------------------------------------------------------- the facts

/// What the predicates read (§6.2's table), implemented over the daemon's state by row D13
/// (`heal::facts`) and over the fixtures in tests. `None` is "this node lacks it": the predicate
/// reading it evaluates false. Every read but [`Facts::file_exists`] and [`Facts::log_tail`] is
/// of state `111d` already holds; none makes a request, opens a socket or spawns a child.
pub trait Facts {
    /// `service_state`: the child watch of a supervised child (`N/supervise.rs` `ChildState`);
    /// `None` when this node does not supervise it.
    fn child_state(&self, id: ServiceId) -> Option<ChildState>;

    /// `restarts_at_least` and `exit_is`: the child's last exit facts (§3.2; `seq` 0 before its
    /// first exit); `None` when this node does not supervise it.
    fn exit_facts(&self, id: ServiceId) -> Option<ExitFacts>;

    /// `service_reason`: the reason code of the row `Registry::snapshot()` publishes for `id`;
    /// `None` when no row is published.
    fn service_reason(&self, id: ServiceId) -> Option<&str>;

    /// `incident_count_at_least`: the open incident's `count` (§3.4).
    fn incident_count(&self) -> u64;

    /// `health_is {of: daemon}`: the health struct `111d` holds (`N/health.rs`, two states);
    /// `None` before its first evaluation.
    fn daemon_health(&self) -> Option<HealthStatus>;

    /// `health_is {of: agent}`: the services probe's last answer for the agent
    /// (`N/services/probe.rs`; [`AgentProbe::of`]); `None` when it kept none (no agent child,
    /// or not probed while the child is not running).
    fn agent_probe(&self) -> Option<AgentProbe>;

    /// `file_exists`: one `metadata()` call for `rel` under `root`, never a read (`rel` matches
    /// `^[a-z0-9._-]+(/[a-z0-9._-]+)*$` with no `.` or `..` part, row D4); `None` when this node
    /// has no such root.
    fn file_exists(&self, root: FileRoot, rel: &str) -> Option<bool>;

    /// `log_contains`: the sanitised tail of an own child's log (`N/services/log.rs` `tail`),
    /// oldest line first; at least the last [`TAIL_LINES`] lines are enough. `None` when the
    /// child has no log on this node. [`evaluate`] calls it at most once per child a run, however
    /// many `log_contains` leaves name the child (§6.2 "one file tail"), and matches every such
    /// leaf against the lines that one call returned.
    fn log_tail(&self, id: ServiceId) -> Option<Cow<'_, [String]>>;

    /// `disk_free_below`: the fabric's `statvfs` figure (`N/fabric/mod.rs` `disk_space`);
    /// `None` when there is none.
    fn disk_space(&self) -> Option<DiskSpace>;

    /// `unclean_exit`: §3.3's run marker as the start found it, `clean: false` read as `true`;
    /// `None` when there was no marker (the first start).
    fn unclean_exit(&self) -> Option<bool>;

    /// `component_enabled`: whether the component is enabled (`Components::status`); `None`
    /// when it is not installed.
    fn component_enabled(&self, id: &str) -> Option<bool>;

    /// `release_at_least`: the running release; `None` when it is not a calver (a dev build).
    fn release(&self) -> Option<Calver>;
}

/// The services probe's last answer for the agent (`N/services/probe.rs`), what
/// `health_is {of: agent}` reads (§6.2, §24 C7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentProbe {
    /// The HTTP status of `/health`: 200 reads `ok`, any other `error`.
    Status(u16),
    /// No answer (a connect, read or time-out failure): `error`.
    Unreachable,
}

impl AgentProbe {
    /// The answer a services probe kept: `None` when it did not run (the child not running).
    pub fn of(answer: &Probe) -> Option<AgentProbe> {
        match answer {
            Probe::NotRun => None,
            Probe::Status(code) => Some(AgentProbe::Status(*code)),
            Probe::Unreachable(_) => Some(AgentProbe::Unreachable),
        }
    }

    /// `ok` for a 200, `error` for anything else (§6.2: v1 reads the code, so the agent's
    /// `degraded`, which answers 200, reads `ok`).
    pub fn health(self) -> Health {
        match self {
            AgentProbe::Status(200) => Health::Ok,
            _ => Health::Error,
        }
    }
}

// ---------------------------------------------------------------- the result

/// One check's value (§3.5 `checks: [{check_id, result}]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckValue {
    /// The check holds.
    pub holds: bool,
    /// A leaf that is not `log_contains` stands in the witness of its value (module doc).
    pub grounded: bool,
}

/// One cause's value (§5.1, §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CauseValue {
    /// Every check of its `when` holds.
    pub satisfied: bool,
    /// Satisfied with no `when` check grounded: by `log_contains` leaves alone (§6.2).
    pub log_only: bool,
    /// Per mille of its `when` checks that held, rounded down (§5.3).
    pub checks_satisfied: u16,
}

/// What a cause files (§5.1, §6.2, §7.3 rule 5).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Files<'p> {
    /// Its own action: a typed action, `advise`, `human_step` or `escalate`.
    Action(&'p Action),
    /// `advise` only: its checks were not all satisfied, or it was satisfied by `log_contains`
    /// leaves alone and its action needs a check that is not one.
    Advise,
}

impl Files<'_> {
    /// The action's name, or `advise`.
    pub fn name(&self) -> &'static str {
        match self {
            Files::Action(a) => a.name(),
            Files::Advise => "advise",
        }
    }
}

/// T0's verdict (§5.1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict<'p> {
    /// Exactly one satisfied cause: the diagnosis, `by: t0`, confidence `{checks_satisfied:
    /// 1000, agreement: rule_only}` (§5.3).
    Diagnosed(&'p Cause),
    /// Several satisfied causes: T1 chooses among them, its enum those causes.
    Several,
    /// No satisfied cause: T1's enum is the playbook's causes plus `unknown`.
    NoCause,
}

/// One playbook's evaluation over one [`Facts`] (§5.1): each check's value and each cause's, in
/// the playbook's order; nothing else is held.
#[derive(Debug, Clone, PartialEq)]
pub struct Evaluation<'p> {
    playbook: &'p Playbook,
    checks: Vec<CheckValue>,
    causes: Vec<CauseValue>,
}

impl<'p> Evaluation<'p> {
    /// The playbook evaluated.
    pub fn playbook(&self) -> &'p Playbook {
        self.playbook
    }

    /// Each check's id and value, in the playbook's order.
    pub fn checks(&self) -> impl Iterator<Item = (&'p str, CheckValue)> + '_ {
        let playbook = self.playbook;
        playbook
            .checks
            .iter()
            .zip(&self.checks)
            .map(|(c, v)| (c.id.as_str(), *v))
    }

    /// The value of the check `id`.
    pub fn check(&self, id: &str) -> Option<CheckValue> {
        let i = self.playbook.checks.iter().position(|c| c.id == id)?;
        self.checks.get(i).copied()
    }

    /// Each cause with its value, in the playbook's order.
    pub fn causes(&self) -> impl Iterator<Item = (&'p Cause, CauseValue)> + '_ {
        let playbook = self.playbook;
        playbook
            .causes
            .iter()
            .zip(&self.causes)
            .map(|(c, v)| (c, *v))
    }

    /// The value of the cause `id`.
    pub fn cause(&self, id: &str) -> Option<CauseValue> {
        let i = self.playbook.causes.iter().position(|c| c.id == id)?;
        self.causes.get(i).copied()
    }

    /// The satisfied causes, in the playbook's order.
    pub fn satisfied(&self) -> impl Iterator<Item = &'p Cause> + '_ {
        self.causes().filter(|(_, v)| v.satisfied).map(|(c, _)| c)
    }

    /// T0's verdict (§5.1).
    pub fn verdict(&self) -> Verdict<'p> {
        let mut satisfied = self.satisfied();
        match (satisfied.next(), satisfied.next()) {
            (Some(one), None) => Verdict::Diagnosed(one),
            (Some(_), Some(_)) => Verdict::Several,
            (None, _) => Verdict::NoCause,
        }
    }

    /// T1's cause enum (§5.1): the satisfied causes when several were; the playbook's causes
    /// plus `unknown` when none was; empty when T0 diagnosed (T1 does not run).
    pub fn t1_enum(&self) -> Vec<&'p str> {
        match self.verdict() {
            Verdict::Diagnosed(_) => Vec::new(),
            Verdict::Several => self.satisfied().map(|c| c.id.as_str()).collect(),
            Verdict::NoCause => self
                .playbook
                .causes
                .iter()
                .map(|c| c.id.as_str())
                .chain([UNKNOWN_CAUSE])
                .collect(),
        }
    }

    /// What the cause `id` files (module doc): the diagnosis's, or the cause T1 picks.
    pub fn files(&self, id: &str) -> Option<Files<'p>> {
        let i = self.playbook.causes.iter().position(|c| c.id == id)?;
        Some(files_of(self.playbook.causes.get(i)?, self.causes.get(i)?))
    }

    /// The playbook's severity (§3.5).
    pub fn severity(&self) -> Severity {
        self.playbook.severity
    }

    /// The incident's T0 result (row D6's `Incidents::record_t0`): each check's id with `true` or
    /// `false`, the satisfied causes, the others as ruled out, and the playbook's severity.
    ///
    /// Every check is recorded or the result is refused whole ([`Unrecordable`]): the evidence
    /// hash `record_t0` takes over the checks is never taken over part of them. A check id the
    /// grammar accepts (1 to 16 B of `a-z0-9_`, row D4) is always one the record takes (1 to 64
    /// printable bytes, §3.5), so only a playbook the grammar did not make is refused.
    pub fn t0_result(&self) -> Result<T0Result, Unrecordable> {
        let word = |b: bool| if b { "true" } else { "false" };
        let checks = self
            .checks()
            .enumerate()
            .map(|(check, (id, v))| {
                incident::Check::new(id, word(v.holds)).ok_or(Unrecordable { check })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(T0Result {
            checks,
            satisfied: self.satisfied().map(|c| c.id.clone()).collect(),
            ruled_out: self
                .causes()
                .filter(|(_, v)| !v.satisfied)
                .map(|(c, _)| c.id.clone())
                .collect(),
            severity: Some(match self.playbook.severity {
                Severity::Warning => incident::Severity::Warning,
                Severity::Error => incident::Severity::Error,
                Severity::Critical => incident::Severity::Critical,
            }),
        })
    }
}

/// [`Evaluation::t0_result`] refused: the playbook's check at index `check` has an id the
/// incident record does not take (§3.5), so no check is recorded. The id itself is not repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unrecordable {
    /// The check's index in the playbook's order.
    pub check: usize,
}

impl std::fmt::Display for Unrecordable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "check {} has an id an incident record does not take",
            self.check
        )
    }
}

impl std::error::Error for Unrecordable {}

fn files_of<'p>(cause: &'p Cause, v: &CauseValue) -> Files<'p> {
    if !v.satisfied || (v.log_only && cause.action.needs_a_non_log_check()) {
        Files::Advise
    } else {
        Files::Action(&cause.action)
    }
}

// ---------------------------------------------------------------- the evaluator

/// Evaluate `playbook` for an incident whose subject is `subject` (the one `"@subject"` names,
/// §6.2) over `facts` (module doc): every check once, then every cause.
pub fn evaluate<'p, F: Facts + ?Sized>(
    playbook: &'p Playbook,
    subject: &str,
    facts: &F,
) -> Evaluation<'p> {
    let mut tails = Tails::new();
    let mut checks = Vec::with_capacity(playbook.checks.len());
    for c in &playbook.checks {
        checks.push(value(&c.test, subject, facts, &mut tails));
    }
    let mut causes = Vec::with_capacity(playbook.causes.len());
    for cause in &playbook.causes {
        let (mut held, mut grounded) = (0usize, false);
        for w in &cause.when {
            // a `when` naming no check of the block holds nothing (the grammar refuses it)
            let v = playbook
                .checks
                .iter()
                .position(|c| &c.id == w)
                .and_then(|i| checks.get(i).copied());
            if let Some(v) = v.filter(|v| v.holds) {
                held += 1;
                grounded |= v.grounded;
            }
        }
        let total = cause.when.len();
        let satisfied = total > 0 && held == total;
        // held ≤ total, so the quotient is at most 1000; no `when`, no check held
        let checks_satisfied = (held * usize::from(PER_MILLE))
            .checked_div(total)
            .map_or(0, |q| u16::try_from(q).unwrap_or(PER_MILLE));
        causes.push(CauseValue {
            satisfied,
            log_only: satisfied && !grounded,
            checks_satisfied,
        });
    }
    Evaluation {
        playbook,
        checks,
        causes,
    }
}

/// [`evaluate`] for a playbook held for an open incident (`Library::open`), with its subject.
pub fn evaluate_held<'p, F: Facts + ?Sized>(held: &'p Held, facts: &F) -> Evaluation<'p> {
    evaluate(held.playbook(), held.subject(), facts)
}

/// Each child's tail as this run first read it (§6.2 "one file tail", module doc): the first
/// `log_contains` leaf on a child reads it through [`Facts::log_tail`], the later leaves on that
/// child match against the same lines. One slot a service, on the stack, dropped with the run:
/// no allocation and nothing kept between runs.
struct Tails<'f>([Option<Option<Cow<'f, [String]>>>; ServiceId::COUNT]);

impl<'f> Tails<'f> {
    fn new() -> Self {
        Tails(Default::default())
    }

    /// The tail of `id`: read on the run's first call for it, the same lines after.
    fn of<F: Facts + ?Sized>(&mut self, id: ServiceId, facts: &'f F) -> Option<&[String]> {
        // a fieldless enum's discriminant, below `ServiceId::COUNT`; `get_mut` never panics
        let slot = self.0.get_mut(id as usize)?;
        slot.get_or_insert_with(|| facts.log_tail(id)).as_deref()
    }
}

/// A test's value and whether a leaf that is not `log_contains` stands in its witness (module
/// doc). Every operand is evaluated: no short cut.
fn value<'f, F: Facts + ?Sized>(
    p: &Predicate,
    subject: &str,
    facts: &'f F,
    tails: &mut Tails<'f>,
) -> CheckValue {
    match p {
        Predicate::All { of } | Predicate::Any { of } => {
            let all = matches!(p, Predicate::All { .. });
            let mut holds = all;
            let (mut true_grounded, mut false_grounded) = (false, false);
            for x in of {
                let v = value(x, subject, facts, tails);
                if all {
                    holds &= v.holds;
                } else {
                    holds |= v.holds;
                }
                if v.holds {
                    true_grounded |= v.grounded;
                } else {
                    false_grounded |= v.grounded;
                }
            }
            CheckValue {
                holds,
                grounded: if holds { true_grounded } else { false_grounded },
            }
        }
        Predicate::Not { of } => {
            let v = value(of, subject, facts, tails);
            CheckValue {
                holds: !v.holds,
                grounded: v.grounded,
            }
        }
        leaf => CheckValue {
            holds: leaf_holds(leaf, subject, facts, tails),
            grounded: !matches!(leaf, Predicate::LogContains { .. }),
        },
    }
}

/// A supervised child's id: the literal, or the incident's subject for `"@subject"` (`None`
/// when the subject is no supervised child).
fn supervised(r: &Ref<Supervised>, subject: &str) -> Option<ServiceId> {
    match r {
        Ref::Id(s) => Some(s.0),
        Ref::Subject => Supervised::parse(subject).map(|s| s.0),
    }
}

/// A service row's id: the literal, or the incident's subject for `"@subject"`.
fn service_row(r: &Ref<ServiceRow>, subject: &str) -> Option<ServiceId> {
    match r {
        Ref::Id(s) => Some(s.0),
        Ref::Subject => ServiceRow::parse(subject).map(|s| s.0),
    }
}

/// One leaf's value: one [`Facts`] read, `false` when it returns `None` (§6.2); a child's tail
/// read once a run ([`Tails`]).
fn leaf_holds<'f, F: Facts + ?Sized>(
    p: &Predicate,
    subject: &str,
    facts: &'f F,
    tails: &mut Tails<'f>,
) -> bool {
    match p {
        Predicate::ServiceState { id, is } => supervised(id, subject)
            .and_then(|id| facts.child_state(id))
            .is_some_and(|s| state_is(s, *is)),
        Predicate::ServiceReason { id, is } => service_row(id, subject)
            .and_then(|id| facts.service_reason(id))
            .is_some_and(|code| code == is.0),
        Predicate::RestartsAtLeast { id, n } => supervised(id, subject)
            .and_then(|id| facts.exit_facts(id))
            .is_some_and(|e| e.restarts_in_window >= n.0),
        Predicate::IncidentCountAtLeast { n } => facts.incident_count() >= u64::from(n.0),
        Predicate::ExitIs(e) => supervised(&e.id, subject)
            .and_then(|id| facts.exit_facts(id))
            .is_some_and(|x| match e.exit {
                Exit::Code(c) => x.code == Some(i32::from(c)),
                Exit::Signal(s) => x.signal == Some(i32::from(s)),
            }),
        Predicate::HealthIs { of, is } => match of {
            HealthOf::Daemon => facts.daemon_health().is_some_and(|h| {
                matches!(
                    (h, is),
                    (HealthStatus::Ok, Health::Ok) | (HealthStatus::Error, Health::Error)
                )
            }),
            HealthOf::Agent => facts.agent_probe().is_some_and(|a| a.health() == *is),
        },
        Predicate::FileExists { root, rel } => facts.file_exists(*root, &rel.0).unwrap_or(false),
        Predicate::LogContains { id, literal } => match supervised(id, subject) {
            Some(id) => tails
                .of(id, facts)
                .is_some_and(|tail| matching_line(tail, &literal.0).is_some()),
            None => false,
        },
        Predicate::DiskFreeBelow { percent } => {
            facts.disk_space().is_some_and(|d| free_below(d, percent.0))
        }
        Predicate::UncleanExit {} => facts.unclean_exit().unwrap_or(false),
        Predicate::ComponentEnabled { id, is } => facts
            .component_enabled(id.as_str())
            .is_some_and(|on| on == *is),
        Predicate::ReleaseAtLeast { calver } => facts.release().is_some_and(|r| r >= calver.0),
        // combinators are `value`'s
        Predicate::All { .. } | Predicate::Any { .. } | Predicate::Not { .. } => false,
    }
}

fn state_is(s: ChildState, is: ChildStateIs) -> bool {
    matches!(
        (s, is),
        (ChildState::Running, ChildStateIs::Running)
            | (ChildState::Backoff, ChildStateIs::Backoff)
            | (ChildState::Degraded, ChildStateIs::Degraded)
            | (ChildState::Stopped, ChildStateIs::Stopped)
    )
}

/// Free space under `percent` % of the filesystem, in integers (a figure with no total, or more
/// free than total, is no figure: `DiskSpace::UNKNOWN` among them).
fn free_below(d: DiskSpace, percent: u8) -> bool {
    d.total > 0
        && d.free <= d.total
        && u128::from(d.free) * 100 < u128::from(percent) * u128::from(d.total)
}

/// The newest line of the window `log_contains` reads that holds `literal` (§6.2): the last
/// [`TAIL_LINES`] lines of `lines` (oldest first) and of those the last [`TAIL_BYTES`], each line
/// counted with its newline, a line the bound cuts read from the cut on. The literal is matched
/// as bytes, no regex; it holds no newline (row D4), so a match never spans lines. The line is
/// returned whole: §3.5's `child_log_tail` excerpt is the line a `log_contains` check matched.
pub fn matching_line<'t>(lines: &'t [String], literal: &str) -> Option<&'t str> {
    let needle = literal.as_bytes();
    if needle.is_empty() {
        return None;
    }
    let mut budget = TAIL_BYTES;
    let start = lines.len().saturating_sub(TAIL_LINES);
    for line in lines[start..].iter().rev() {
        // its newline first: the window is the text's last bytes, which end in one
        budget = budget.checked_sub(1)?;
        let b = line.as_bytes();
        let take = b.len().min(budget);
        if b[b.len() - take..]
            .windows(needle.len())
            .any(|w| w == needle)
        {
            return Some(line);
        }
        budget -= take;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::heal::playbook::grammar::{parse_block, MAX_CHECK_ID};

    /// Facts held in memory, every read counted.
    #[derive(Default)]
    struct Mem {
        state: Option<ChildState>,
        exit: Option<ExitFacts>,
        reason: Option<&'static str>,
        count: u64,
        daemon: Option<HealthStatus>,
        agent: Option<AgentProbe>,
        file: Option<bool>,
        tail: Option<Vec<String>>,
        disk: Option<DiskSpace>,
        unclean: Option<bool>,
        component: Option<bool>,
        release: Option<Calver>,
        reads: std::cell::Cell<usize>,
    }

    impl Mem {
        fn read(&self) {
            self.reads.set(self.reads.get() + 1);
        }
    }

    impl Facts for Mem {
        fn child_state(&self, _: ServiceId) -> Option<ChildState> {
            self.read();
            self.state
        }
        fn exit_facts(&self, _: ServiceId) -> Option<ExitFacts> {
            self.read();
            self.exit
        }
        fn service_reason(&self, _: ServiceId) -> Option<&str> {
            self.read();
            self.reason
        }
        fn incident_count(&self) -> u64 {
            self.read();
            self.count
        }
        fn daemon_health(&self) -> Option<HealthStatus> {
            self.read();
            self.daemon
        }
        fn agent_probe(&self) -> Option<AgentProbe> {
            self.read();
            self.agent
        }
        fn file_exists(&self, _: FileRoot, _: &str) -> Option<bool> {
            self.read();
            self.file
        }
        fn log_tail(&self, _: ServiceId) -> Option<Cow<'_, [String]>> {
            self.read();
            self.tail.as_deref().map(Cow::Borrowed)
        }
        fn disk_space(&self) -> Option<DiskSpace> {
            self.read();
            self.disk
        }
        fn unclean_exit(&self) -> Option<bool> {
            self.read();
            self.unclean
        }
        fn component_enabled(&self, _: &str) -> Option<bool> {
            self.read();
            self.component
        }
        fn release(&self) -> Option<Calver> {
            self.read();
            self.release
        }
    }

    const HEAD: &str =
        "schema = 1\n[match]\nlayer = 3\nsubject = \"model\"\nreason = \"child_exit\"\n";

    /// A playbook of one check `c` testing `test`, and one advise cause on it.
    fn one(test: &str) -> Playbook {
        let block = format!(
            "{HEAD}[[check]]\nid = \"c\"\ntest = {test}\n[[cause]]\nid = \"k\"\nwhen = [\"c\"]\n\
             action = {{ action = \"advise\", text = \"x\" }}\n"
        );
        parse_block(&block).unwrap_or_else(|r| panic!("{r}\n{block}"))
    }

    fn holds(test: &str, facts: &Mem) -> bool {
        let p = one(test);
        evaluate(&p, "model", facts).check("c").unwrap().holds
    }

    fn lines(n: usize, each: usize) -> Vec<String> {
        (0..n).map(|_| "x".repeat(each)).collect()
    }

    #[test]
    fn the_window_is_the_last_100_lines_and_8_kib() {
        // the literal in the oldest of 101 lines is outside the window, in the oldest of 100
        // inside
        let mut t = lines(100, 10);
        t.insert(0, "needle here".into());
        assert_eq!(matching_line(&t, "needle"), None);
        t.remove(1);
        assert_eq!(matching_line(&t, "needle"), Some("needle here"));
        // 8 KiB: 81 newer lines of 100 B with their newlines are 8,181 B, so of the oldest line
        // its newline and its last 10 B are read (8,192 - 8,181 - 1)
        let mut t = lines(81, 100);
        t.insert(0, format!("needle{}", "y".repeat(94)));
        assert_eq!(matching_line(&t, "needle"), None, "cut before the literal");
        t[0] = format!("{}needle{}", "y".repeat(91), "z".repeat(3));
        assert!(matching_line(&t, "needle").is_some(), "inside the cut");
        t[0] = format!("{}needle{}", "y".repeat(90), "z".repeat(4));
        assert!(matching_line(&t, "needle").is_some(), "starts on the cut");
        t[0] = format!("{}needle{}", "y".repeat(89), "z".repeat(5));
        assert_eq!(matching_line(&t, "needle"), None, "one byte before the cut");
        // one line fewer and the whole oldest line is read
        t.remove(1);
        assert!(matching_line(&t, "needle").is_some());
        // one line over the window: its last 8,191 B (its newline is the window's last byte)
        let big = format!("needle{}", "x".repeat(8191));
        assert_eq!(matching_line(std::slice::from_ref(&big), "needle"), None);
        let big = format!("needle{}", "x".repeat(8185));
        assert!(matching_line(std::slice::from_ref(&big), "needle").is_some());
        // the newest matching line, whole; nothing empty matches
        let t = vec!["a needle 1".to_string(), "b needle 2".into(), "c".into()];
        assert_eq!(matching_line(&t, "needle"), Some("b needle 2"));
        assert_eq!(matching_line(&t, ""), None);
        assert_eq!(matching_line(&[], "needle"), None);
        // bytes, no regex, case as written
        let t = vec!["a.b".to_string(), "Needle".into()];
        assert_eq!(matching_line(&t, "a?b"), None);
        assert_eq!(matching_line(&t, "needle"), None);
        assert_eq!(matching_line(&t, "a.b"), Some("a.b"));
        // a cut inside a multi-byte character neither panics nor matches across it
        let t = vec![format!("é{}", "x".repeat(8190))];
        assert_eq!(matching_line(&t, "é"), None);
        assert!(matching_line(&t, "xx").is_some());
    }

    #[test]
    fn a_predicate_reading_what_the_node_lacks_is_false() {
        let none = Mem::default();
        for test in [
            "{ p = \"service_state\", id = \"model\", is = \"stopped\" }",
            "{ p = \"service_reason\", id = \"model\", is = \"health_error\" }",
            "{ p = \"restarts_at_least\", id = \"model\", n = 1 }",
            "{ p = \"exit_is\", id = \"model\", code = 0 }",
            "{ p = \"health_is\", of = \"daemon\", is = \"error\" }",
            "{ p = \"health_is\", of = \"agent\", is = \"error\" }",
            "{ p = \"file_exists\", root = \"run\", rel = \"x\" }",
            "{ p = \"log_contains\", id = \"model\", literal = \"x\" }",
            "{ p = \"disk_free_below\", percent = 99 }",
            "{ p = \"unclean_exit\" }",
            "{ p = \"component_enabled\", id = \"kiwix\", is = false }",
            "{ p = \"release_at_least\", calver = \"2020.01.01\" }",
        ] {
            assert!(!holds(test, &none), "{test}");
        }
        // the combinators apply as written: `not` of a lacking read holds
        assert!(holds(
            "{ p = \"not\", of = { p = \"component_enabled\", id = \"kiwix\", is = true } }",
            &none
        ));
        // `@subject` naming no supervised child reads nothing
        let p = one("{ p = \"service_state\", id = \"@subject\", is = \"running\" }");
        let up = Mem {
            state: Some(ChildState::Running),
            ..Mem::default()
        };
        assert!(evaluate(&p, "model", &up).check("c").unwrap().holds);
        assert!(!evaluate(&p, "kb", &up).check("c").unwrap().holds);
        assert_eq!(
            up.reads.get(),
            1,
            "no read for a subject that resolves to nothing"
        );
    }

    #[test]
    fn each_predicate_reads_its_fact() {
        let f = Mem {
            state: Some(ChildState::Degraded),
            exit: Some(ExitFacts {
                seq: 40,
                code: None,
                signal: Some(9),
                requested: false,
                restarts_in_window: 4,
            }),
            reason: Some("health_503"),
            count: 3,
            daemon: Some(HealthStatus::Ok),
            agent: Some(AgentProbe::Status(503)),
            file: Some(true),
            tail: Some(vec!["llama: failed to allocate buffer".into()]),
            disk: Some(DiskSpace {
                free: 49,
                total: 1000,
            }),
            unclean: Some(true),
            component: Some(false),
            release: Some("2026.11.16".parse().unwrap()),
            ..Mem::default()
        };
        for (test, want) in [
            (
                "{ p = \"service_state\", id = \"model\", is = \"degraded\" }",
                true,
            ),
            (
                "{ p = \"service_state\", id = \"model\", is = \"running\" }",
                false,
            ),
            (
                "{ p = \"service_reason\", id = \"model\", is = \"health_503\" }",
                true,
            ),
            (
                "{ p = \"service_reason\", id = \"model\", is = \"health_error\" }",
                false,
            ),
            // restarts_in_window, never seq nor the incident's count
            ("{ p = \"restarts_at_least\", id = \"model\", n = 4 }", true),
            (
                "{ p = \"restarts_at_least\", id = \"model\", n = 5 }",
                false,
            ),
            ("{ p = \"incident_count_at_least\", n = 3 }", true),
            ("{ p = \"incident_count_at_least\", n = 4 }", false),
            ("{ p = \"exit_is\", id = \"model\", signal = 9 }", true),
            ("{ p = \"exit_is\", id = \"model\", code = 9 }", false),
            ("{ p = \"health_is\", of = \"daemon\", is = \"ok\" }", true),
            (
                "{ p = \"health_is\", of = \"daemon\", is = \"error\" }",
                false,
            ),
            (
                "{ p = \"health_is\", of = \"agent\", is = \"error\" }",
                true,
            ),
            ("{ p = \"health_is\", of = \"agent\", is = \"ok\" }", false),
            (
                "{ p = \"file_exists\", root = \"state\", rel = \"heal/run\" }",
                true,
            ),
            (
                "{ p = \"log_contains\", id = \"model\", literal = \"failed to allocate\" }",
                true,
            ),
            (
                "{ p = \"log_contains\", id = \"model\", literal = \"Failed\" }",
                false,
            ),
            // 4.9 % free
            ("{ p = \"disk_free_below\", percent = 5 }", true),
            ("{ p = \"disk_free_below\", percent = 4 }", false),
            ("{ p = \"unclean_exit\" }", true),
            (
                "{ p = \"component_enabled\", id = \"kiwix\", is = false }",
                true,
            ),
            (
                "{ p = \"component_enabled\", id = \"kiwix\", is = true }",
                false,
            ),
            (
                "{ p = \"release_at_least\", calver = \"2026.11.16\" }",
                true,
            ),
            (
                "{ p = \"release_at_least\", calver = \"2026.11.16.2\" }",
                false,
            ),
            (
                "{ p = \"release_at_least\", calver = \"2025.12.31\" }",
                true,
            ),
        ] {
            let before = f.reads.get();
            assert_eq!(holds(test, &f), want, "{test}");
            assert_eq!(f.reads.get(), before + 1, "one read: {test}");
        }
    }

    #[test]
    fn the_agent_reads_ok_only_for_a_200() {
        assert_eq!(AgentProbe::of(&Probe::NotRun), None);
        assert_eq!(
            AgentProbe::of(&Probe::Status(200)),
            Some(AgentProbe::Status(200))
        );
        assert_eq!(
            AgentProbe::of(&Probe::Unreachable("refused".into())),
            Some(AgentProbe::Unreachable)
        );
        assert_eq!(AgentProbe::Status(200).health(), Health::Ok);
        for p in [
            AgentProbe::Status(503),
            AgentProbe::Status(500),
            AgentProbe::Status(204),
            AgentProbe::Unreachable,
        ] {
            assert_eq!(p.health(), Health::Error, "{p:?}");
        }
    }

    #[test]
    fn disk_figures_in_integers() {
        let d = |free, total| DiskSpace { free, total };
        assert!(free_below(d(9, 100), 10));
        assert!(!free_below(d(10, 100), 10), "at the bound is not below");
        assert!(!free_below(DiskSpace::UNKNOWN, 99));
        assert!(!free_below(d(5, 0), 99));
        assert!(
            !free_below(d(101, 100), 99),
            "more free than total is no figure"
        );
        assert!(free_below(d(u64::MAX / 100, u64::MAX), 2), "no overflow");
        assert!(!free_below(d(u64::MAX, u64::MAX), 99));
    }

    #[test]
    fn log_text_alone_files_advise() {
        let block = format!(
            "{HEAD}[[check]]\nid = \"either\"\ntest = {{ p = \"any\", of = [\
             {{ p = \"service_state\", id = \"model\", is = \"degraded\" }}, \
             {{ p = \"log_contains\", id = \"model\", literal = \"oom\" }}] }}\n\
             [[check]]\nid = \"logged\"\n\
             test = {{ p = \"log_contains\", id = \"model\", literal = \"oom\" }}\n\
             [[check]]\nid = \"both\"\ntest = {{ p = \"all\", of = [\
             {{ p = \"unclean_exit\" }}, \
             {{ p = \"log_contains\", id = \"model\", literal = \"oom\" }}] }}\n\
             [[check]]\nid = \"calm\"\ntest = {{ p = \"not\", of = {{ p = \"any\", of = [\
             {{ p = \"service_state\", id = \"model\", is = \"degraded\" }}, \
             {{ p = \"log_contains\", id = \"model\", literal = \"panic\" }}] }} }}\n\
             [[cause]]\nid = \"restart\"\nwhen = [\"either\"]\n\
             action = {{ action = \"service.restart\", service_id = \"@subject\" }}\n\
             [[cause]]\nid = \"look\"\nwhen = [\"logged\"]\n\
             action = {{ action = \"escalate\", task = \"diagnose\" }}\n\
             [[cause]]\nid = \"grounded\"\nwhen = [\"logged\", \"both\"]\n\
             action = {{ action = \"service.restart\", service_id = \"model\" }}\n\
             [[cause]]\nid = \"steady\"\nwhen = [\"calm\"]\n\
             action = {{ action = \"human_step\", steps = [\"Wait.\"] }}\n"
        );
        let p = parse_block(&block).unwrap_or_else(|r| panic!("{r}"));
        let oom = Mem {
            state: Some(ChildState::Running),
            tail: Some(vec!["oom".into()]),
            unclean: Some(true),
            ..Mem::default()
        };
        let e = evaluate(&p, "model", &oom);
        // `any` held through its log leaf alone; `all` held with a leaf that is not log text;
        // `not any` held on two false leaves, one not log text
        let v = |id| e.check(id).unwrap();
        assert_eq!(
            v("either"),
            CheckValue {
                holds: true,
                grounded: false
            }
        );
        assert_eq!(
            v("logged"),
            CheckValue {
                holds: true,
                grounded: false
            }
        );
        assert_eq!(
            v("both"),
            CheckValue {
                holds: true,
                grounded: true
            }
        );
        assert_eq!(
            v("calm"),
            CheckValue {
                holds: true,
                grounded: true
            }
        );
        assert!(e.cause("restart").unwrap().log_only);
        assert_eq!(e.files("restart"), Some(Files::Advise));
        // escalate and advise stand on log text (the grammar's own rule)
        assert!(e.cause("look").unwrap().log_only);
        assert_eq!(e.files("look").map(|f| f.name()), Some("escalate"));
        assert!(!e.cause("grounded").unwrap().log_only);
        assert_eq!(
            e.files("grounded").map(|f| f.name()),
            Some("service.restart")
        );
        assert_eq!(e.files("steady").map(|f| f.name()), Some("human_step"));

        // the degraded child grounds `either`; a failing operand does not count for a holding
        // `any`
        let degraded = Mem {
            state: Some(ChildState::Degraded),
            tail: Some(vec!["oom".into()]),
            ..Mem::default()
        };
        let e = evaluate(&p, "model", &degraded);
        assert_eq!(
            e.files("restart").map(|f| f.name()),
            Some("service.restart")
        );
        // `calm` fails: its `any` holds through the degraded child
        assert!(!e.check("calm").unwrap().holds);
        assert_eq!(
            e.files("steady"),
            Some(Files::Advise),
            "not satisfied: advise"
        );

        // a read this node lacks is a false leaf that is not log text: it grounds the `not` as
        // a running child does
        let lacking = Mem {
            tail: Some(vec![]),
            ..Mem::default()
        };
        let e = evaluate(&p, "model", &lacking);
        assert_eq!(
            e.check("calm").unwrap(),
            CheckValue {
                holds: true,
                grounded: true
            }
        );
    }

    #[test]
    fn per_mille_and_the_verdict() {
        let block = format!(
            "{HEAD}[[check]]\nid = \"a\"\ntest = {{ p = \"unclean_exit\" }}\n\
             [[check]]\nid = \"b\"\ntest = {{ p = \"incident_count_at_least\", n = 2 }}\n\
             [[check]]\nid = \"c\"\ntest = {{ p = \"disk_free_below\", percent = 50 }}\n\
             [[cause]]\nid = \"ab\"\nwhen = [\"a\", \"b\"]\n\
             action = {{ action = \"advise\", text = \"ab\" }}\n\
             [[cause]]\nid = \"abc\"\nwhen = [\"a\", \"b\", \"c\"]\n\
             action = {{ action = \"advise\", text = \"abc\" }}\n\
             [[cause]]\nid = \"c_only\"\nwhen = [\"c\"]\n\
             action = {{ action = \"advise\", text = \"c\" }}\n"
        );
        let p = parse_block(&block).unwrap();
        // a and b hold, c does not: `ab` alone is satisfied
        let f = Mem {
            unclean: Some(true),
            count: 2,
            ..Mem::default()
        };
        let e = evaluate(&p, "model", &f);
        let pm = |id| e.cause(id).unwrap().checks_satisfied;
        assert_eq!((pm("ab"), pm("abc"), pm("c_only")), (1000, 666, 0));
        match e.verdict() {
            Verdict::Diagnosed(c) => assert_eq!(c.id, "ab"),
            other => panic!("{other:?}"),
        }
        assert!(e.t1_enum().is_empty());
        let t0 = e.t0_result().expect("every check recorded");
        let checks: Vec<(&str, &str)> = t0
            .checks
            .iter()
            .map(|c| (c.check_id(), c.result()))
            .collect();
        assert_eq!(checks, [("a", "true"), ("b", "true"), ("c", "false")]);
        assert_eq!(t0.satisfied, ["ab"]);
        assert_eq!(t0.ruled_out, ["abc", "c_only"]);
        assert_eq!(t0.severity, Some(incident::Severity::Warning));

        // every check holds: three causes, T1 chooses among them
        let all = Mem {
            unclean: Some(true),
            count: 2,
            disk: Some(DiskSpace { free: 1, total: 10 }),
            ..Mem::default()
        };
        let e = evaluate(&p, "model", &all);
        assert_eq!(e.verdict(), Verdict::Several);
        assert_eq!(e.t1_enum(), ["ab", "abc", "c_only"]);
        // none holds: the playbook's causes plus `unknown`
        let e = evaluate(&p, "model", &Mem::default());
        assert_eq!(e.verdict(), Verdict::NoCause);
        assert_eq!(e.t1_enum(), ["ab", "abc", "c_only", "unknown"]);
        assert!(e
            .causes()
            .all(|(_, v)| v.checks_satisfied == 0 && !v.satisfied));
        // the same facts, the same result: nothing is kept between runs
        assert_eq!(evaluate(&p, "model", &all), evaluate(&p, "model", &all));
    }

    #[test]
    fn every_leaf_is_read_once_with_no_short_cut() {
        // `all` whose first operand fails and `any` whose first holds still read the rest; the
        // second `log_contains` on the agent reads no tail of its own (one tail a child a run)
        let p = one(
            "{ p = \"any\", of = [{ p = \"all\", of = [{ p = \"unclean_exit\" }, \
             { p = \"file_exists\", root = \"data\", rel = \"x\" }] }, \
             { p = \"incident_count_at_least\", n = 1 }, \
             { p = \"log_contains\", id = \"agent\", literal = \"x\" }, \
             { p = \"log_contains\", id = \"agent\", literal = \"y\" }] }",
        );
        let f = Mem {
            count: 1,
            ..Mem::default()
        };
        assert!(evaluate(&p, "model", &f).check("c").unwrap().holds);
        assert_eq!(f.reads.get(), 4);
    }

    #[test]
    fn every_check_id_the_grammar_accepts_is_one_a_record_takes() {
        // the grammar's ids (1 to MAX_CHECK_ID B of a-z, 0-9, _) against the record's (1 to 64
        // printable bytes, §3.5): the shortest and the longest of each byte class are recorded
        let one_id = |id: &str| {
            format!(
                "{HEAD}[[check]]\nid = \"{id}\"\ntest = {{ p = \"unclean_exit\" }}\n\
                 [[cause]]\nid = \"k\"\nwhen = [\"{id}\"]\n\
                 action = {{ action = \"advise\", text = \"x\" }}\n"
            )
        };
        let classes = ('a'..='z').chain('0'..='9').chain(['_']);
        for c in classes {
            for len in [1, MAX_CHECK_ID] {
                let id = c.to_string().repeat(len);
                let p = parse_block(&one_id(&id)).unwrap_or_else(|r| panic!("{id}: {r}"));
                let t0 = evaluate(&p, "model", &Mem::default())
                    .t0_result()
                    .unwrap_or_else(|e| panic!("{id}: {e}"));
                assert_eq!(t0.checks.len(), 1, "{id}");
                assert_eq!(t0.checks[0].check_id(), id);
            }
        }
        // one byte past the grammar's bound is refused before any evaluation
        assert!(parse_block(&one_id(&"a".repeat(MAX_CHECK_ID + 1))).is_err());

        // a playbook the grammar did not make, with an id the record refuses (too long, a space,
        // a byte that is not ASCII), refuses the result whole: no check is dropped from it
        let mut p = parse_block(&one_id("a")).unwrap();
        let second = p.checks[0].clone();
        p.checks.push(second);
        for bad in ["x".repeat(65), "a b".to_string(), "\u{e9}".to_string()] {
            p.checks[1].id = bad.clone();
            let e = evaluate(&p, "model", &Mem::default());
            assert_eq!(e.checks().count(), 2);
            assert_eq!(e.t0_result(), Err(Unrecordable { check: 1 }), "{bad:?}");
        }
        assert_eq!(
            Unrecordable { check: 1 }.to_string(),
            "check 1 has an id an incident record does not take"
        );
    }
}
