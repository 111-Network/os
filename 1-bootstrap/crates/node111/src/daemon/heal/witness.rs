//! Layer 9 (§3.3 rules 1, 5 and 7; §3.4 the Layer 1 row and rule 3; Layer 8's J2; row D12): the run
//! marker and the start facts. To come in this file: D16 (the J2 fold and the open incidents at
//! start).
//!
//! **The run marker** `state/heal/run` = `{schema: 1, boot_id, release, clean, starts}`, atomic,
//! 0600, at most [`MARKER_MAX`] bytes: written `clean: false` at start, before the daemon serves and
//! with `starts` the old value plus one (0 when there was none), and rewritten `clean: true` at a
//! graceful stop ([`Run::stopped`]). So a marker that reads `clean: false` at a start is a run that
//! did not stop by itself.
//!
//! **The start step** ([`start`]), once `node/lock` is held and before the node-state store: the
//! marker, the witness inbox and the update tombstone are read, nothing written; then the armed undo
//! record is reconciled (the hook row D21 fills, which needs the old marker's `release` and
//! `starts`); then the marker is rewritten. A daemon refused `node/lock` (status 75) never gets here
//! and leaves all of it as it stood.
//!
//! **The files are not trusted**: the previous run, a shell hook or another hand left them, cut,
//! empty, huge or not ours. Each is opened with `O_NOFOLLOW` and `O_NONBLOCK`, only a regular file
//! is read, and never more than its bound (of an inbox its tail, the newest lines); a line outside
//! §3.3 rule 4's grammar is no inbox line. A file that cannot be read counts as absent, says so in
//! one line on stderr without its content, and never stops the start.
//!
//! **The two tables** of §3.3 rule 5 ([`InboxLine::class`], [`StartFacts::facts`]) give the
//! occurrences, which [`StartFacts::record`] opens or bumps in the incident table, one `incident`
//! frame each. Each inbox line is classified alone; a clean exit (`success`, a code of 0) and a
//! refused `node/lock` (75) count nothing. **The witness** is the unit's `ExecStopPost=` line or, on
//! Termux, the runit `finish` hook with the bytes this release carries (rule 7). Without it the
//! marker alone is classified, with the evidence `witness: absent`, and `witness_absent` opens; both
//! files are written by the installer only and never from here.
//!
//! **One revert, one incident.** Nothing clears the update tombstone: it stands, at every later
//! start, until the next update. So it opens `update_reverted` only while the release it names may
//! have run last: by the marker, or by an exit in the inbox beyond the one of the marker's own run.
//! Without the witness the marker alone says so, and a revert of a release that died before it wrote
//! one is not told.
//!
//! **What closes** (§3.4 rule 3). The start facts, `self_recovered`, once the daemon has served for
//! the supervisor's `crash_loop_window_secs`: one `tokio::time::sleep` armed when it serves
//! ([`Opened::serving`]), none when nothing opened. No line can arrive meanwhile (the witness writes
//! after an exit), so nothing is read again. `witness_absent` closes at a start that finds the
//! witness. Nothing here starts a model task or a delegation.
//!
//! **Until row D16** both files stay as they are (J2: only a write of the fold clears them), so
//! every start classifies the lines still standing, those of earlier starts included; and the facts
//! live in this process only. The marker is rewritten before they are kept (rule 5's order): a
//! daemon that dies in between leaves its own, and the next start reads `unclean_exit` for an
//! `unclean_boot` and nothing for a `release_reverted_at_start`.

use super::incident::{Closing, Fingerprint, IncidentId, Mark, NewEvidence, Observed, Occurrence};
use super::observer::{publish, Table, Tick};
use crate::calver::Calver;
use crate::daemon::dashboard::ApiState;
use crate::daemon::state::heal::{prepare_dir, J2File};
use crate::daemon::supervise::BackoffPolicy;
use crate::daemon::DaemonLayout;
use crate::heal_witness::{BootId, BOOT_ID_PATH, INBOX_LINES, LINE_MAX, RESULT_MAX, TAIL_MAX};
use crate::probation::Journal;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::task::JoinHandle;

/// The most a marker written here takes (§3.3 rule 1; §21 disk).
pub const MARKER_MAX: usize = 128;

/// The most of each file the start step reads, the inbox apart ([`TAIL_MAX`]): sizes before parse.
const MARKER_READ_MAX: u64 = 1024;
const TOMBSTONE_READ_MAX: u64 = 4 * 1024;
const UNIT_READ_MAX: u64 = 64 * 1024;
const BOOT_ID_READ_MAX: u64 = 64;

/// The longest release word a marker carries, which keeps it inside [`MARKER_MAX`].
const RELEASE_MAX: usize = 24;

/// What a marker or a line says when the boot id, or a marker when the release, is not known.
const UNKNOWN: &str = "-";

/// The unit and its witness line (§3.3 rules 2 and 7), and the runit hook under the node's root,
/// with the bytes `111 install --phone` pushes (`install/phone/mod.rs`).
const UNIT: &str = "/etc/systemd/system/111node.service";
const UNIT_KEY: &str = "ExecStopPost=";
const UNIT_WITNESS: &str = "/usr/local/bin/111 heal-witness";
const SV_FINISH_AT: &str = "sv/111node/finish";
const SV_FINISH: &[u8] = include_bytes!("../../../../../termux/sv/111node/finish");

/// The code a daemon refused `node/lock` exits with, and the evidence its line is kept with
/// (§3.3 rule 5; Layer 8 §13.2).
const HELD_CODE: u16 = 75;
pub const HELD_NOTE: &str = "a store verb held `node/lock`";

/// The subjects and reasons of §3.4's Layer 1 row that start facts open.
const DAEMON: &str = "111d";
const UPDATER: &str = "updater";
const UNCLEAN_EXIT: &str = "unclean_exit";
const UNCLEAN_BOOT: &str = "unclean_boot";
const WATCHDOG_KILL: &str = "watchdog_kill";
const KILLED_BY_OS: &str = "killed_by_os";
const WITNESS_ABSENT: &str = "witness_absent";
const UPDATE_REVERTED: &str = "update_reverted";
const RELEASE_REVERTED: &str = "release_reverted_at_start";

// ---------------------------------------------------------------- where

/// Where the out-of-process witness lives (§3.3 rule 7).
#[derive(Debug, Clone)]
pub enum WitnessAt {
    /// Linux: the systemd unit.
    Unit(PathBuf),
    /// Termux: the runit `finish` hook.
    Hook(PathBuf),
}

/// What the start step reads and writes.
#[derive(Debug, Clone)]
pub struct Places {
    pub layout: DaemonLayout,
    pub boot_id: PathBuf,
    pub witness: WitnessAt,
}

impl Places {
    /// This node's own.
    pub fn production(layout: &DaemonLayout) -> Places {
        Places {
            layout: layout.clone(),
            boot_id: BOOT_ID_PATH.into(),
            witness: if crate::config::on_termux() {
                WitnessAt::Hook(layout.root.join(SV_FINISH_AT))
            } else {
                WitnessAt::Unit(UNIT.into())
            },
        }
    }

    fn heal(&self) -> PathBuf {
        crate::daemon::state::heal::dir(&self.layout.root)
    }
}

// ---------------------------------------------------------------- the marker

/// The run marker (§3.3 rule 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunMarker {
    pub schema: u32,
    /// 32 hex digits, or `-` when the kernel's boot id cannot be read.
    pub boot_id: String,
    /// The basename of `current`, or `-` with none.
    pub release: String,
    /// The run stopped by itself.
    pub clean: bool,
    /// The starts before this one, since the marker was first written.
    pub starts: u32,
}

impl RunMarker {
    /// One this module could have written, whatever the bytes are.
    fn parse(bytes: &[u8]) -> Option<RunMarker> {
        let m: RunMarker = serde_json::from_slice(bytes).ok()?;
        let boot_ok = m.boot_id == UNKNOWN
            || BootId::parse(m.boot_id.as_bytes()).is_some_and(|b| b.as_str() == m.boot_id);
        (m.schema == 1 && boot_ok && release_word(&m.release) == m.release).then_some(m)
    }
}

/// `s` as a release word of the marker, `-` for anything else.
fn release_word(s: &str) -> &str {
    let ok = (1..=RELEASE_MAX).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    if ok {
        s
    } else {
        UNKNOWN
    }
}

/// This run's marker, held for the daemon's life.
#[derive(Debug)]
pub struct Run {
    heal: PathBuf,
    marker: RunMarker,
}

impl Run {
    pub fn marker(&self) -> &RunMarker {
        &self.marker
    }

    /// A graceful stop (§3.3 rule 1): the marker rewritten `clean: true`, the daemon's last write.
    pub fn stopped(mut self) {
        self.marker.clean = true;
        self.write();
    }

    /// The marker as it stands. One that cannot be written is said on stderr and stops nothing.
    fn write(&self) {
        let written = prepare_dir(&self.heal)
            .map_err(anyhow::Error::from)
            .and_then(|()| Ok(serde_json::to_vec(&self.marker)?))
            .and_then(|json| {
                let at = self.heal.join(J2File::Run.name());
                crate::util::fs::atomic_write(&at, &json, 0o600)
            });
        if let Err(e) = written {
            eprintln!("111 heal: the run marker was not written: {e:#}");
        }
    }
}

// ---------------------------------------------------------------- the inbox

/// One line of `state/heal/inbox` (§3.3 rule 4), in its `v1` grammar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxLine {
    text: String,
    result: String,
    code: Option<u16>,
    signal: Option<u16>,
}

/// What a line says of the exit it witnessed (§3.3 rule 5's first table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineClass {
    /// A clean exit.
    Clean,
    /// A daemon refused `node/lock`: kept with its code and [`HELD_NOTE`], never counted.
    Held,
    /// `(1, 111d, reason)`.
    Fault(&'static str),
}

impl InboxLine {
    /// `None` for anything outside the grammar.
    pub fn parse(raw: &[u8]) -> Option<InboxLine> {
        fn number(v: &str) -> Option<Option<u16>> {
            if v == UNKNOWN {
                return Some(None);
            }
            let digits = (1..=3).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| v.parse().ok()).flatten().map(Some)
        }
        if raw.len() > LINE_MAX {
            return None;
        }
        let text = std::str::from_utf8(raw).ok()?;
        let mut fields = text.strip_prefix("v1 boot=")?.split(' ');
        let boot = fields.next()?;
        let result = fields.next()?.strip_prefix("result=")?;
        let code = number(fields.next()?.strip_prefix("code=")?)?;
        let signal = number(fields.next()?.strip_prefix("signal=")?)?;
        let boot_ok = boot == UNKNOWN
            || BootId::parse(boot.as_bytes()).is_some_and(|parsed| parsed.as_str() == boot);
        let result_ok = (1..=RESULT_MAX).contains(&result.len())
            && result
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        (boot_ok && result_ok && fields.next().is_none()).then(|| InboxLine {
            text: text.to_string(),
            result: result.to_string(),
            code,
            signal,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// §3.3 rule 5's first table. `termux`: the line is the runit hook's, where a SIGKILL is
    /// Android's own.
    pub fn class(&self, termux: bool) -> LineClass {
        match (self.result.as_str(), self.code, self.signal) {
            ("success", ..) | ("exit", Some(0), _) => LineClass::Clean,
            ("exit" | "exit-code", Some(HELD_CODE), _) => LineClass::Held,
            ("watchdog", ..) => LineClass::Fault(WATCHDOG_KILL),
            ("signal", _, Some(9)) if termux => LineClass::Fault(KILLED_BY_OS),
            _ => LineClass::Fault(UNCLEAN_EXIT),
        }
    }
}

// ---------------------------------------------------------------- the start step

/// What the start step read (§3.3 rule 5).
#[derive(Debug)]
pub struct StartFacts {
    /// The previous run's marker.
    pub marker: Option<RunMarker>,
    /// The inbox, oldest first.
    pub lines: Vec<InboxLine>,
    /// `state/update.json`.
    pub tombstone: Option<Journal>,
    /// The witness is in place (rule 7).
    pub witness: bool,
    /// This boot's id and the running release, `-` when not known.
    pub boot_id: String,
    pub release: String,
    termux: bool,
}

/// Occurrences of one Layer 1 fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub subject: &'static str,
    pub reason: &'static str,
    pub times: u64,
    pub evidence: Vec<NewEvidence>,
}

/// The start step (module doc), under `node/lock`. `reconcile` runs between the read of the old
/// marker and its rewrite (§3.3 rule 5's order; row D21's place).
pub fn start(places: &Places, reconcile: impl FnOnce(&StartFacts)) -> (Run, StartFacts) {
    let facts = StartFacts::read(places);
    reconcile(&facts);
    let run = Run {
        heal: places.heal(),
        marker: RunMarker {
            schema: 1,
            boot_id: facts.boot_id.clone(),
            release: facts.release.clone(),
            clean: false,
            starts: facts
                .marker
                .as_ref()
                .map_or(0, |m| m.starts.saturating_add(1)),
        },
    };
    run.write();
    (run, facts)
}

impl StartFacts {
    fn read(places: &Places) -> StartFacts {
        let heal = places.heal();
        let marker = read(
            &heal.join(J2File::Run.name()),
            MARKER_READ_MAX,
            Over::Refuse,
        )
        .and_then(|b| parsed("the run marker", RunMarker::parse(&b)));
        let inbox = read(&heal.join(J2File::Inbox.name()), TAIL_MAX, Over::Tail);
        let journal = places.layout.state_dir().join("update.json");
        let tombstone = read(&journal, TOMBSTONE_READ_MAX, Over::Refuse).and_then(|b| {
            let journal = serde_json::from_slice::<Journal>(&b).ok();
            parsed("the update journal", journal.filter(|j| j.schema == 1))
        });
        let boot_id = read(&places.boot_id, BOOT_ID_READ_MAX, Over::Refuse)
            .and_then(|b| BootId::parse(&b))
            .map_or_else(|| UNKNOWN.to_string(), |b| b.as_str().to_string());
        let release = crate::update_helper::current_version(&places.layout).unwrap_or_default();
        StartFacts {
            marker,
            lines: inbox_lines(&inbox.unwrap_or_default()),
            tombstone,
            witness: witness_present(&places.witness),
            boot_id,
            release: release_word(&release).to_string(),
            termux: matches!(places.witness, WitnessAt::Hook(_)),
        }
    }

    /// The occurrences, by §3.3 rule 5's two tables: the lines oldest first, the marker, the
    /// tombstone, then the witness's absence.
    pub fn facts(&self) -> Vec<Fact> {
        let mut facts = Vec::new();
        let lines = self.witnessed();
        for line in lines {
            if let LineClass::Fault(reason) = line.class(self.termux) {
                add(
                    &mut facts,
                    DAEMON,
                    reason,
                    NewEvidence::witness_line(&line.text),
                );
            }
        }
        let absent = || (!self.witness).then(NewEvidence::witness_absent);
        if let Some(marker) = self.marker.as_ref().filter(|m| !m.clean) {
            let unknown = marker.boot_id == UNKNOWN || self.boot_id == UNKNOWN;
            if marker.boot_id != self.boot_id && !unknown {
                add(&mut facts, DAEMON, UNCLEAN_BOOT, absent());
            } else if lines.is_empty() {
                // the same boot, or no telling: with lines, the lines decide
                add(&mut facts, DAEMON, UNCLEAN_EXIT, absent());
            }
        }
        if let Some(reverted) = self.reverted_update() {
            let evidence = Some(NewEvidence::update_tombstone(reverted));
            add(&mut facts, UPDATER, UPDATE_REVERTED, evidence);
        } else if self.release_went_back() {
            add(&mut facts, UPDATER, RELEASE_REVERTED, None);
        }
        if !self.witness {
            add(&mut facts, DAEMON, WITNESS_ABSENT, absent());
        }
        facts
    }

    /// The lines to classify: without the witness those standing are an earlier witness's, and the
    /// marker alone counts (rule 7).
    fn witnessed(&self) -> &[InboxLine] {
        if self.witness {
            &self.lines
        } else {
            &[]
        }
    }

    /// The tombstone of an update that was taken back: over, never confirmed, not what runs, and
    /// not told of by an earlier start (nothing ever clears it).
    fn reverted_update(&self) -> Option<&Journal> {
        self.tombstone.as_ref().filter(|j| {
            !j.pending
                && !j.health_confirmed
                && self.release != UNKNOWN
                && j.version != self.release
                && self.may_have_run_last(&j.version)
        })
    }

    /// `version` may have run after the last start that told its facts: the marker is its own or
    /// names no release, or more exits stand in the inbox than the marker's own run left, so a
    /// daemon died since, before its marker or before the fold that keeps what it told (J2).
    fn may_have_run_last(&self, version: &str) -> bool {
        let Some(m) = &self.marker else { return true };
        let exited = |l: &&InboxLine| l.class(self.termux) != LineClass::Held;
        let exits = self.witnessed().iter().filter(exited).count();
        m.release == version || m.release == UNKNOWN || exits > 1
    }

    /// The previous run's release is above the running one.
    fn release_went_back(&self) -> bool {
        let calver = |s: &str| s.parse::<Calver>().ok();
        self.marker
            .as_ref()
            .and_then(|m| calver(&m.release))
            .zip(calver(&self.release))
            .is_some_and(|(was, now)| was > now)
    }

    /// Opens or bumps the facts' incidents in `api`'s table, a frame each, and closes
    /// `witness_absent` when the witness is there again.
    pub fn record(self, api: &ApiState, tick: &Tick) -> Opened {
        let shared = Table::of(api);
        let mut table = shared.lock();
        let mut recovering = Vec::new();
        if self.witness {
            let absent = Fingerprint::of(DAEMON, WITNESS_ABSENT)
                .and_then(|fp| Some(table.find(&fp)?.id().clone()));
            if let Some(id) = absent {
                recovered(&mut table, &id, api, tick);
            }
        }
        for fact in self.facts() {
            let Some(fp) = Fingerprint::of(fact.subject, fact.reason) else {
                continue;
            };
            let occurrence = Occurrence {
                at: Mark::now(tick()),
                times: fact.times,
                evidence: fact.evidence,
            };
            let id = match table.observe(fp, occurrence) {
                Ok(Observed::Overflow) => continue,
                Ok(
                    Observed::Opened(id)
                    | Observed::Bumped(id)
                    | Observed::Reopened(id)
                    | Observed::Dismissed(id),
                ) => id,
                Err(e) => {
                    eprintln!("111 heal: {} not recorded: {e}", fact.reason);
                    continue;
                }
            };
            if let Some(incident) = table.get(&id) {
                publish(&api.events, incident);
            }
            if fact.reason != WITNESS_ABSENT {
                recovering.push(id);
            }
        }
        Opened(recovering)
    }
}

/// One more occurrence of a fact, its evidence the newest.
fn add(
    facts: &mut Vec<Fact>,
    subject: &'static str,
    reason: &'static str,
    evidence: Option<NewEvidence>,
) {
    let evidence = evidence.into_iter().collect();
    match facts.iter_mut().find(|f| f.reason == reason) {
        Some(fact) => {
            fact.times += 1;
            fact.evidence = evidence;
        }
        None => facts.push(Fact {
            subject,
            reason,
            times: 1,
            evidence,
        }),
    }
}

// ---------------------------------------------------------------- the close

/// The incidents the start facts opened, which close once the daemon has served for the window.
#[derive(Debug)]
pub struct Opened(Vec<IncidentId>);

/// [`Opened`]'s one sleep, if it needs one.
pub struct Window(Option<JoinHandle<()>>);

impl Opened {
    /// The daemon serves from now on (§3.3 rule 5's last paragraph).
    pub fn serving(self, api: &Arc<ApiState>, tick: Tick) -> Window {
        let secs = BackoffPolicy::default().crash_loop_window_secs;
        self.serving_for(api, tick, Duration::from_secs(secs))
    }

    /// [`Opened::serving`] with another window (tests).
    pub fn serving_for(self, api: &Arc<ApiState>, tick: Tick, window: Duration) -> Window {
        if self.0.is_empty() {
            return Window(None);
        }
        let api: Weak<ApiState> = Arc::downgrade(api);
        Window(Some(tokio::spawn(async move {
            tokio::time::sleep(window).await;
            if let Some(api) = api.upgrade() {
                let shared = Table::of(&api);
                let mut table = shared.lock();
                for id in &self.0 {
                    recovered(&mut table, id, &api, &tick);
                }
            }
        })))
    }
}

impl Window {
    /// The daemon stops serving: what has not closed stays open.
    pub fn stop(self) {
        if let Some(sleep) = self.0 {
            sleep.abort();
        }
    }

    /// A sleep was armed.
    pub fn armed(&self) -> bool {
        self.0.is_some()
    }
}

/// `id` closed `self_recovered`, with its frame; nothing when it is not open.
fn recovered(table: &mut super::incident::Incidents, id: &IncidentId, api: &ApiState, tick: &Tick) {
    if table
        .close(id, Closing::SelfRecovered, Mark::now(tick()))
        .is_ok()
    {
        if let Some(incident) = table.get(id) {
            publish(&api.events, incident);
        }
    }
}

// ---------------------------------------------------------------- the reads

/// A file over its bound: refused, or its tail from the start of a whole line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Over {
    Refuse,
    Tail,
}

/// The file at `path` within `cap` (module doc, "The files are not trusted"); `None` when absent,
/// and, said on stderr, when it cannot be read as one of ours.
fn read(path: &Path, cap: u64, over: Over) -> Option<Vec<u8>> {
    let refused = |why: &dyn std::fmt::Display| {
        eprintln!("111 heal: {} not read: {why}", path.display());
        None
    };
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let mut file = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return refused(&e),
    };
    let from = match file.metadata() {
        Ok(m) if !m.is_file() => return refused(&"not a regular file"),
        Ok(m) => m.len().saturating_sub(cap),
        Err(e) => return refused(&e),
    };
    if from > 0 && over == Over::Refuse {
        return refused(&"too large");
    }
    let mut bytes = Vec::new();
    let done = file
        .seek(SeekFrom::Start(from))
        .and_then(|_| file.take(cap).read_to_end(&mut bytes));
    if let Err(e) = done {
        return refused(&e);
    }
    if from > 0 {
        let whole = bytes.iter().position(|&b| b == b'\n');
        bytes.drain(..whole.map_or(bytes.len(), |i| i + 1));
    }
    Some(bytes)
}

/// `value`, or one line on stderr that `what` is not ours.
fn parsed<T>(what: &str, value: Option<T>) -> Option<T> {
    if value.is_none() {
        eprintln!("111 heal: {what} is not one of ours: ignored");
    }
    value
}

/// The newest [`INBOX_LINES`] lines of the grammar, oldest first.
fn inbox_lines(bytes: &[u8]) -> Vec<InboxLine> {
    let mut lines = Vec::new();
    let mut other = 0u32;
    for raw in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        match InboxLine::parse(raw) {
            Some(line) => lines.push(line),
            None => other += 1,
        }
    }
    if other > 0 {
        eprintln!("111 heal: {other} lines of the inbox are no witness's: ignored");
    }
    lines.drain(..lines.len().saturating_sub(INBOX_LINES));
    lines
}

/// Rule 7: the unit holds the witness's `ExecStopPost=` line; the hook's bytes are this release's.
fn witness_present(at: &WitnessAt) -> bool {
    match at {
        WitnessAt::Unit(path) => {
            read(path, UNIT_READ_MAX, Over::Refuse).is_some_and(|b| unit_has_witness(&b))
        }
        WitnessAt::Hook(path) => {
            let cap = SV_FINISH.len() as u64 + 1;
            read(path, cap, Over::Refuse).is_some_and(|b| b == SV_FINISH)
        }
    }
}

/// An empty `ExecStopPost=` drops the ones before it (systemd.service(5)).
fn unit_has_witness(unit: &[u8]) -> bool {
    String::from_utf8_lossy(unit)
        .lines()
        .filter_map(|l| l.trim().strip_prefix(UNIT_KEY))
        .fold(false, |found, command| match command.trim() {
            "" => false,
            command => found || command == UNIT_WITNESS,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT: &str = "f873725214f34204bca0aa8a822e4e08";

    #[test]
    fn the_largest_marker_is_inside_its_bound() {
        let marker = RunMarker {
            schema: 1,
            boot_id: BOOT.into(),
            release: release_word(&"9".repeat(RELEASE_MAX)).into(),
            clean: false,
            starts: u32::MAX,
        };
        let json = serde_json::to_vec(&marker).unwrap();
        assert_eq!(marker.release.len(), RELEASE_MAX);
        assert_eq!(json.len(), MARKER_MAX);
        assert_eq!(RunMarker::parse(&json), Some(marker));
    }

    #[test]
    fn a_marker_no_run_wrote_is_none() {
        let ok = format!(
            r#"{{"schema":1,"boot_id":"{BOOT}","release":"2026.10.12","clean":false,"starts":4}}"#
        );
        assert_eq!(RunMarker::parse(ok.as_bytes()).unwrap().starts, 4);
        let bad = [
            String::new(),
            "null".into(),
            "[]".into(),
            ok[..ok.len() - 1].to_string(),
            ok.replace("\"schema\":1", "\"schema\":2"),
            ok.replace(BOOT, &BOOT.to_uppercase()),
            ok.replace(BOOT, "../../etc"),
            ok.replace("2026.10.12", "a b"),
            ok.replace("2026.10.12", &"9".repeat(RELEASE_MAX + 1)),
            ok.replace(":4}", ":-1}"),
            ok.replace(":4}", ":4294967296}"),
            ok.replace("false", "0"),
        ];
        for text in bad {
            assert_eq!(RunMarker::parse(text.as_bytes()), None, "{text}");
        }
    }

    #[test]
    fn a_line_outside_the_grammar_is_no_line() {
        let ok = format!("v1 boot={BOOT} result=signal code=- signal=9");
        assert_eq!(InboxLine::parse(ok.as_bytes()).unwrap().text(), ok);
        let bad = [
            String::new(),
            "v1".into(),
            ok.replace("v1", "v2"),
            ok.replace(BOOT, "nope"),
            ok.replace(BOOT, &BOOT.to_uppercase()),
            ok.replace("signal code", "Signal code"),
            ok.replace("result=signal", "result="),
            ok.replace("result=signal", "result=a-word-of-17-byte"),
            ok.replace("signal=9", "signal="),
            ok.replace("signal=9", "signal=+9"),
            ok.replace("signal=9", "signal=1000"),
            ok[..ok.len() - 9].to_string(),
            format!("{ok} more"),
            format!("{ok} "),
            format!(" {ok}"),
            format!("{ok}{}", "0".repeat(LINE_MAX)),
        ];
        for text in bad {
            assert_eq!(InboxLine::parse(text.as_bytes()), None, "{text}");
        }
        assert_eq!(InboxLine::parse(b"v1 boot=\xff"), None);
        // every line of the grammar is evidence as it stands
        assert!(NewEvidence::witness_line(&ok).is_some());
    }

    #[test]
    fn the_shipped_unit_has_the_witness_and_a_reset_or_a_comment_has_not() {
        let shipped = include_str!("../../../../../systemd/111node.service");
        assert!(unit_has_witness(shipped.as_bytes()));
        let line = format!("{UNIT_KEY}{UNIT_WITNESS}");
        for (unit, want) in [
            (line.clone(), true),
            (format!("{UNIT_KEY}/bin/true\n{line}\n"), true),
            (format!("{line}\n{UNIT_KEY}\n"), false),
            (format!("# {line}\n"), false),
            (format!("{line} --off\n"), false),
            (shipped.replace(&line, ""), false),
            (String::new(), false),
        ] {
            assert_eq!(unit_has_witness(unit.as_bytes()), want, "{unit}");
        }
    }
}
