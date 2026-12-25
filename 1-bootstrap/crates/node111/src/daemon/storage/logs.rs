//! Layer 8 (`os/8-storage/README.md` §13.8; §4.1 `logs`; §4.2 item 3; §4.3 step 5; §22 D15; row
//! D12): the child log rings, an additive amendment of locked Layer 1 (§21 L1).
//!
//! **What is capped**: every file `supervise::open_log` opened since the daemon started, and the
//! children's logs an earlier run left, which the budget's start names (`agent/111-agent.log`,
//! `agent/llama-server.log`, `rns/rnsd.log`, the Meshtastic children's, each component's), recorded
//! with [`opened`] and listed by [`capped`]. On Termux the budget's start names one more, the
//! daemon's own (`config::TERMUX_LOG`), which `termux/sv/111node/run` appends to as `open_log`
//! does. `agent/events.jsonl` keeps its own FIFO and is only counted; the journald namespace keeps
//! its own cap.
//!
//! **The ring** ([`on_pass`], §4.3 step 5). One `stat` per log; one over `logs.max_file_bytes` is
//! rotated ([`rotate`]): its last half is copied to `<name>.1`, replacing it, and the log is
//! truncated to zero, never renamed, because the child holds its descriptor (§22 D15): `O_APPEND`,
//! so its next write lands at the new end. "Half" is half the cap, so a log found far over it
//! (one that grew for months before this release) leaves a `.1` the reserve counts (each cap × 1.5).
//! Never less than [`KEPT_MIN`] of it, though: the setting takes any cap from 1 byte, and half of a
//! few bytes would keep nothing of a child's last words. Only under a cap below twice that can a
//! `.1` be larger than the reserve counts.
//!
//! **What can be lost.** All but the last half, by design. Of what the child writes while its log
//! is rotated: a line that lands between the read that found the log's end and the truncation, two
//! adjacent system calls; the slow part (the copy, its sync) comes before, and what was written
//! during it is appended to `.1` first. A child that writes more in that time than a rotation keeps
//! loses what is past it, so the pass always ends.
//!
//! **A stop between two steps** loses nothing: the copy is synced under a temporary name and
//! renamed over the old `.1` before the truncation, so either the log still holds everything (the
//! next pass rotates it again) or `.1` holds its tail. After a power cut the lines written during
//! the copy are as durable as the child's own unsynced writes.
//!
//! **A full disk** cannot hold the copy: what this rotation drops is freed inside the log first (a
//! hole), and the copy retried once.
//!
//! **Files** are opened `O_NOFOLLOW | O_NONBLOCK` and must be regular: a log someone made a symlink
//! is neither rotated nor counted, which is said once it is over the cap (a log directory may be a
//! link: only the last name is refused), and a symlink at `.1` is replaced, never followed. A
//! failure leaves the log as it was, is said once, and is tried again on the next pass.
//!
//! **Never adds** (§1 rule 2): a timer, a watcher, a task, a read of a log below its cap;
//! `state/storage.json` is read once, by the first pass that finds a child's log.

use crate::daemon::housekeeping::PassCtx;
use crate::daemon::state;
use crate::daemon::storage::settings::{self, ReadError, DEFAULT_LOG_MAX_FILE_BYTES};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// A log's kept half beside it (§13.8): `<name>.1`.
const KEPT: &str = ".1";
/// The kept half while it is copied; one a crash left is removed by the next rotation.
const PART: &str = ".1.tmp";
/// The least a rotation keeps of a log, whatever the cap: 64 KiB, several hundred lines.
const KEPT_MIN: u64 = 64 * 1024;
/// The agent's event FIFO under the root, capped by the agent itself (`A/src/events.rs`).
const EVENTS: &str = "agent/events.jsonl";
/// The FIFO's part of the `logs` reserve (§4.2 item 3): 1 MiB.
const EVENTS_RESERVE: u64 = 1024 * 1024;

/// The daemon's child logs.
static RINGS: Rings = Rings::new();

/// The logs `open_log` opened and the cap in force.
struct Rings {
    /// Each path, with the failure last said about it (said once, not on every pass).
    opened: Mutex<BTreeMap<PathBuf, Option<String>>>,
    /// `logs.max_file_bytes`, once read or set.
    max: Mutex<Option<u64>>,
    /// The failure to read the settings last said.
    unread: Mutex<Option<ReadError>>,
    /// Held by a whole rotation; never by [`opened`], so no spawn waits for a copy.
    rotating: Mutex<()>,
}

/// The `logs` class's figure (§4.1) from one `stat` per file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Figure {
    /// The capped logs that exist.
    pub files: u64,
    /// Their bytes, their `.1` halves' and `agent/events.jsonl`'s.
    pub bytes: u64,
}

impl Figure {
    /// The `logs` reserve (§4.2 item 3): each cap × 1.5 (the file and its `.1` half) for the
    /// capped logs that exist, plus 1 MiB for `agent/events.jsonl`.
    pub fn reserve(&self, max_file_bytes: u64) -> u64 {
        max_file_bytes
            .saturating_add(max_file_bytes / 2)
            .saturating_mul(self.files)
            .saturating_add(EVENTS_RESERVE)
    }
}

/// `supervise::open_log` opened `path` for a child: its log is capped from now on (§13.8).
pub fn opened(path: &Path) {
    RINGS.record(path);
}

/// Every log recorded with [`opened`] since the daemon started, whether or not it still exists.
pub fn capped() -> Vec<PathBuf> {
    RINGS.capped()
}

/// The `logs` class's figure (§4.1), and through it the reserve: one `stat` per file, no read.
pub fn figure(root: &Path) -> Figure {
    RINGS.figure(root)
}

/// `logs.max_file_bytes` as the pass applies it: read once from `state/storage.json`, then as
/// [`set_max_file_bytes`] left it. A file that cannot be read, or an invalid one that cannot be
/// moved aside, is asked again at the next call.
pub fn max_file_bytes() -> Result<u64, ReadError> {
    RINGS.max_file_bytes(state_dir().as_deref())
}

/// The cap from now on: whoever loads or changes the setting calls it once the file holds it
/// (row D14's `PATCH`), so no pass reads the file again.
pub fn set_max_file_bytes(bytes: u64) {
    *lock(&RINGS.max) = Some(bytes);
}

/// §4.3 step 5: each capped log over its cap rotates (§13.8).
pub fn on_pass(_ctx: &PassCtx) {
    RINGS.on_pass(state_dir().as_deref());
}

/// The daemon's `state/`, from the store `state::start` made current (`<root>/node/state.db`).
fn state_dir() -> Option<PathBuf> {
    let store = state::current()?;
    Some(store.path().ancestors().nth(2)?.join("state"))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Rings {
    const fn new() -> Rings {
        Rings {
            opened: Mutex::new(BTreeMap::new()),
            max: Mutex::new(None),
            unread: Mutex::new(None),
            rotating: Mutex::new(()),
        }
    }

    fn record(&self, path: &Path) {
        lock(&self.opened).entry(path.to_path_buf()).or_default();
    }

    fn capped(&self) -> Vec<PathBuf> {
        lock(&self.opened).keys().cloned().collect()
    }

    fn figure(&self, root: &Path) -> Figure {
        let mut f = Figure::default();
        for log in self.capped() {
            if let Some(n) = size(&log) {
                f.files += 1;
                f.bytes += n;
            }
            f.bytes += size(&beside(&log, KEPT)).unwrap_or(0);
        }
        f.bytes += size(&root.join(EVENTS)).unwrap_or(0);
        f
    }

    /// No state directory (no daemon started one): the default, not kept. An invalid file that could
    /// not be moved aside is still the one a human repairs, so it is no reading either.
    fn max_file_bytes(&self, state_dir: Option<&Path>) -> Result<u64, ReadError> {
        if let Some(max) = *lock(&self.max) {
            return Ok(max);
        }
        let Some(dir) = state_dir else {
            return Ok(DEFAULT_LOG_MAX_FILE_BYTES);
        };
        let loaded = settings::load(dir)?;
        if loaded.invalid.is_some_and(|i| i.moved_to.is_none()) {
            let why = "it is invalid and cannot be moved aside";
            return Err(io::Error::new(ErrorKind::InvalidData, why).into());
        }
        let read = loaded.settings.log_max_file_bytes();
        // a value set while the file was read stands
        Ok(*lock(&self.max).get_or_insert(read))
    }

    /// One pass. With settings that cannot be read nothing rotates: the cap may be a larger one a
    /// human set, and the next pass asks again.
    fn on_pass(&self, state_dir: Option<&Path>) {
        let logs = self.capped();
        if logs.is_empty() {
            return;
        }
        let max = match self.max_file_bytes(state_dir) {
            Ok(max) => max,
            Err(e) => {
                let mut said = lock(&self.unread);
                if said.as_ref() != Some(&e) {
                    eprintln!("111 storage: {e}; no child log rotates until it is read");
                    *said = Some(e);
                }
                return;
            }
        };
        let over: Vec<PathBuf> = logs
            .into_iter()
            .filter(|log| grown(log).is_some_and(|n| n > max))
            .collect();
        if over.is_empty() {
            return;
        }
        blocking(|| {
            let _one = lock(&self.rotating);
            for log in over {
                let done = rotate(&log, max, &mut |_| Ok(()));
                self.report(&log, done);
            }
        });
    }

    /// Says a failure once, until it changes or the log rotates. A log removed meanwhile (its
    /// component's "remove files") is no failure.
    fn report(&self, log: &Path, done: io::Result<()>) {
        let why = match done {
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
                Some("it is a symlink, which the log ring never follows".to_string())
            }
            done => done.err().map(|e| e.to_string()),
        };
        let line = why.map(|why| {
            let log = log.display();
            format!("111 storage: {log} is over its cap and cannot rotate: {why}")
        });
        let mut opened = lock(&self.opened);
        let said = opened.entry(log.to_path_buf()).or_default();
        if let Some(line) = line.as_ref().filter(|l| said.as_ref() != Some(l)) {
            eprintln!("{line}");
        }
        *said = line;
    }
}

/// The step a rotation is about to take, for the tests to write or to stop there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The tail is copied under the temporary name and synced.
    Copy,
    /// The copy replaces `<name>.1`.
    Replace,
    /// What the child wrote meanwhile is appended to `<name>.1`.
    CatchUp,
    /// The log is truncated.
    Truncate,
}

/// Rotates the log at `path` if it is over `max` bytes (module doc). An error leaves the log's tail
/// where it was.
fn rotate(
    path: &Path,
    max: u64,
    before: &mut impl FnMut(Step) -> io::Result<()>,
) -> io::Result<()> {
    let log = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let meta = log.metadata()?;
    if !meta.file_type().is_file() || meta.len() <= max {
        return Ok(());
    }
    let most = (max / 2).max(KEPT_MIN);
    let start = meta.len().saturating_sub(most);
    let mode = meta.permissions().mode() & 0o777;
    let mut kept = match keep(path, &log, start, most, mode, before) {
        Err(e) if full(&e) && punch(&log, start).is_ok() => {
            keep(path, &log, start, most, mode, before)?
        }
        done => done?,
    };
    before(Step::CatchUp)?;
    // from here on nothing slow: the read that finds the end is followed by the truncation
    copy(&mut (&log).take(most), &mut kept)?;
    before(Step::Truncate)?;
    log.set_len(0)
}

/// Copies at most `most` bytes from `start` of `log` over `<name>.1`: synced under the temporary
/// name, renamed, the directory synced. Leaves `log` read up to where the copy ended and returns
/// `.1`, open at its end. On an error the old `.1` stands and no temporary file is left.
fn keep(
    path: &Path,
    log: &File,
    start: u64,
    most: u64,
    mode: u32,
    before: &mut impl FnMut(Step) -> io::Result<()>,
) -> io::Result<File> {
    let part = beside(path, PART);
    let copied = (|| {
        match fs::remove_file(&part) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        // exclusive, and never readable by more than the log is
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&part)?;
        before(Step::Copy)?;
        let mut from = log;
        from.seek(SeekFrom::Start(start))?;
        copy(&mut from.take(most), &mut out)?;
        out.sync_all()?;
        before(Step::Replace)?;
        fs::rename(&part, beside(path, KEPT))?;
        Ok(out)
    })();
    match copied {
        Ok(out) => {
            File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()?;
            Ok(out)
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

/// `io::copy` by plain reads and writes. Handed two files it would choose `copy_file_range`, which
/// the seccomp filter of an Android app may answer by killing the process (not verified on a phone).
fn copy(from: &mut dyn Read, to: &mut File) -> io::Result<u64> {
    io::copy(from, to)
}

/// The disk (or this user's quota) has no room.
fn full(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded)
}

/// Frees the first `len` bytes of `log` in place, its size and the rest unchanged. An error where
/// the filesystem has no holes (FAT).
fn punch(log: &File, len: u64) -> io::Result<()> {
    let len = libc::off_t::try_from(len).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    let flags = libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE;
    // SAFETY: fallocate(2) on a descriptor `log` owns; no memory is passed
    match unsafe { libc::fallocate(log.as_raw_fd(), flags, 0, len) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Where the older half of a rotated log is kept: a reader that finds too few lines in the log goes on there.
pub fn kept(log: &Path) -> PathBuf {
    beside(log, KEPT)
}

/// `path` with `suffix` after its file name.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// A regular file's size from one `stat`; `None` for anything else, a symlink included.
fn size(path: &Path) -> Option<u64> {
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.file_type().is_file())
        .map(|m| m.len())
}

/// The size of the regular file a child writes through `path`, from one `stat` that follows a
/// symlink as `open_log` does: [`rotate`] then refuses the link, and that is said.
fn grown(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    meta.file_type().is_file().then_some(meta.len())
}

/// Runs `f`, which waits on the disk, without holding a runtime worker (as `state::blocking`).
fn blocking<R>(f: impl FnOnce() -> R) -> R {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::supervise::{spawn_child, BackoffPolicy, ChildSpec, ChildState, ChildStdio};
    use std::io::Write;
    use std::os::unix::fs::{symlink, MetadataExt};
    use std::time::Duration;

    /// The cap of the tests that need no real 4 MiB: the smallest whose half is what is kept.
    const CAP: u64 = 2 * KEPT_MIN;

    /// `n` bytes of numbered lines: every part of it is told apart from every other.
    fn lines(n: usize) -> Vec<u8> {
        let mut out: Vec<u8> = (0..)
            .flat_map(|i: u32| format!("line {i:08}\n").into_bytes())
            .take(n)
            .collect();
        out[n - 1] = b'\n';
        out
    }

    fn append(path: &Path, bytes: &[u8]) {
        let mut f = OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    /// A log of `n` bytes in `dir`, its `.1` and its temporary name.
    fn log(dir: &Path, n: usize) -> (PathBuf, PathBuf, PathBuf) {
        let path = dir.join("child.log");
        fs::write(&path, lines(n)).unwrap();
        let (kept, part) = (beside(&path, KEPT), beside(&path, PART));
        (path, kept, part)
    }

    fn go(_: Step) -> io::Result<()> {
        Ok(())
    }

    async fn until(what: &str, f: impl Fn() -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(20);
        while !f() {
            assert!(tokio::time::Instant::now() < end, "{what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A child that writes `before`, waits for the file `go`, then writes `after`.
    fn writer(dir: &Path, name: &str) -> (ChildSpec, PathBuf) {
        let log = dir.join(format!("{name}.log"));
        let go = dir.join("go");
        let script = "echo before >&2; while [ ! -e \"$1\" ]; do sleep 0.02; done; \
                      echo after >&2; exec sleep 30";
        let spec = ChildSpec {
            name: name.into(),
            program: "/bin/sh".into(),
            args: ["-c", script, "sh", go.to_str().unwrap()]
                .map(String::from)
                .to_vec(),
            env: vec![],
            backoff: BackoffPolicy::default(),
            stdout_log: Some(log.clone()),
        };
        (spec, log)
    }

    /// G14 (6), end to end: `open_log` records both kinds of child, the daemon's own pass rotates
    /// what is over the default cap, and the running children go on at the new end.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_child_log_past_the_cap_is_rotated_on_the_pass_and_the_child_writes_on() {
        let dir = tempfile::tempdir().unwrap();
        let (plain, plain_log) = writer(dir.path(), "plain");
        let (piped, piped_log) = writer(dir.path(), "piped");
        let (small, small_log) = writer(dir.path(), "small");
        let cap = DEFAULT_LOG_MAX_FILE_BYTES;
        let old = lines(cap as usize + 1);
        fs::write(&plain_log, &old).unwrap();
        fs::write(&piped_log, &old).unwrap();
        let children = [
            spawn_child(plain),
            spawn_child(piped.with_stdio(ChildStdio::Piped)),
            spawn_child(small),
        ];
        let logs = [&plain_log, &piped_log, &small_log];
        for (child, log) in children.iter().zip(logs) {
            until("the child runs", || child.state() == ChildState::Running).await;
            assert!(capped().contains(log), "open_log records {log:?}");
        }
        // `before` is in the log, or in `.1` when another test's pass rotated it already
        for log in logs {
            until("before is written", || {
                [log.clone(), beside(log, KEPT)]
                    .iter()
                    .any(|p| fs::read(p).is_ok_and(|b| b.ends_with(b"before\n")))
            })
            .await;
        }

        on_pass(&PassCtx::default());

        for log in [&plain_log, &piped_log] {
            assert!(size(log).unwrap() <= cap, "at most the cap after the pass");
            let mut all = fs::read(beside(log, KEPT)).unwrap();
            all.extend(fs::read(log).unwrap());
            let mut want = old[old.len() - (all.len() - b"before\n".len())..].to_vec();
            want.extend(b"before\n");
            assert!(all == want, "the previous tail, whole and in order");
            assert!(all.len() as u64 >= cap / 2, "half the cap: {}", all.len());
        }
        assert_eq!(fs::read(&small_log).unwrap(), b"before\n");
        assert!(!beside(&small_log, KEPT).exists(), "below its cap");

        let ends: Vec<Vec<u8>> = logs.iter().map(|l| fs::read(l).unwrap()).collect();
        fs::write(dir.path().join("go"), b"").unwrap();
        for (log, end) in logs.iter().zip(&ends) {
            let want = [end.as_slice(), b"after\n"].concat();
            until("after is written at the new end, with no hole", || {
                fs::read(log).unwrap() == want
            })
            .await;
        }
        for child in &children {
            child.stop_and_wait(Duration::from_secs(5)).await;
        }
    }

    /// The daemon's own log on Termux: the shipped `run`, with a stand-in for the daemon that writes
    /// to its stderr before and after the pass.
    #[test]
    fn the_log_termuxs_run_script_appends_to_rotates_under_it() {
        let prefix = tempfile::tempdir().unwrap();
        let bin = prefix.path().join("var/lib/111/current/bin");
        fs::create_dir_all(&bin).unwrap();
        let daemon = b"#!/bin/sh\necho before >&2\nread -r _\necho after >&2\n";
        fs::write(bin.join("111"), daemon).unwrap();
        fs::set_permissions(bin.join("111"), fs::Permissions::from_mode(0o755)).unwrap();
        let log = prefix.path().join("var/log/111node.log");
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(&log, lines(3 * CAP as usize)).unwrap();
        let run = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../termux/sv/111node/run");
        let mut child = std::process::Command::new("sh")
            .arg(run)
            .env("PREFIX", prefix.path())
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !fs::read(&log).unwrap().ends_with(b"before\n") {
            assert!(std::time::Instant::now() < end, "it never started");
            std::thread::sleep(Duration::from_millis(10));
        }

        let rings = Rings::new();
        *lock(&rings.max) = Some(CAP);
        rings.record(&log);
        rings.on_pass(None);
        assert_eq!(size(&log), Some(0));
        let kept = fs::read(beside(&log, KEPT)).unwrap();
        assert_eq!(kept.len() as u64, CAP / 2);
        assert!(kept.ends_with(b"111node: starting\nbefore\n"));

        child.stdin.take().unwrap().write_all(b"go\n").unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(fs::read(&log).unwrap(), b"after\n", "at the new end");
        assert_eq!(rings.figure(prefix.path()).bytes, CAP / 2 + 6);
    }

    #[test]
    fn a_log_at_its_cap_stays_and_one_over_it_leaves_half_the_cap_in_dot_1() {
        let dir = tempfile::tempdir().unwrap();
        let (path, kept, part) = log(dir.path(), CAP as usize);
        rotate(&path, CAP, &mut |s| panic!("{s:?} at the cap")).unwrap();
        assert_eq!(size(&path), Some(CAP));
        assert!(!kept.exists());

        // far over the cap (a log older than this release): still half the cap, never half of it
        let all = lines(20 * CAP as usize);
        fs::write(&path, &all).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        fs::write(&kept, b"the older half").unwrap();
        let inode = fs::metadata(&path).unwrap().ino();
        rotate(&path, CAP, &mut go).unwrap();
        assert_eq!(size(&path), Some(0));
        let now = fs::metadata(&path).unwrap().ino();
        assert_eq!(now, inode, "truncated in place, never renamed");
        assert_eq!(
            fs::read(&kept).unwrap(),
            all[all.len() - CAP as usize / 2..]
        );
        let mode = fs::metadata(&kept).unwrap().mode() & 0o777;
        assert_eq!(mode & !0o640, 0, "never wider than the log: {mode:o}");
        assert!(!part.exists());
    }

    /// The setting takes any cap from 1 byte (§15.1): half of that would be nothing.
    #[test]
    fn a_tiny_cap_still_keeps_the_last_64_kib() {
        for cap in [1, 300] {
            let dir = tempfile::tempdir().unwrap();
            let (path, kept, _) = log(dir.path(), 400);
            let late = lines(1000);
            rotate(&path, cap, &mut |s| {
                if s == Step::CatchUp {
                    append(&path, &late);
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(size(&path), Some(0), "cap {cap}");
            let want = [lines(400), late].concat();
            assert_eq!(fs::read(&kept).unwrap(), want, "cap {cap}: the whole log");

            let all = lines(3 * KEPT_MIN as usize);
            fs::write(&path, &all).unwrap();
            rotate(&path, cap, &mut go).unwrap();
            assert_eq!(size(&path), Some(0), "cap {cap}");
            assert!(fs::read(&kept).unwrap() == all[2 * KEPT_MIN as usize..]);
        }
    }

    #[test]
    fn what_the_child_writes_during_the_copy_is_kept_and_a_flood_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (path, kept, _) = log(dir.path(), 2 * CAP as usize);
        let half = CAP as usize / 2;
        let tail = lines(2 * CAP as usize)[2 * CAP as usize - half..].to_vec();
        rotate(&path, CAP, &mut |s| {
            match s {
                Step::Copy => append(&path, b"during the copy\n"),
                Step::Replace => append(&path, b"during the sync\n"),
                Step::CatchUp => append(&path, b"just before\n"),
                Step::Truncate => {}
            }
            Ok(())
        })
        .unwrap();
        let want = [
            &tail[..],
            b"during the copy\nduring the sync\njust before\n",
        ];
        assert_eq!(fs::read(&kept).unwrap(), want.concat());
        assert_eq!(size(&path), Some(0));

        let flood = lines(10 * CAP as usize);
        append(&path, &flood);
        rotate(&path, CAP, &mut |s| {
            if s == Step::CatchUp {
                append(&path, &flood);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(size(&path), Some(0), "the pass ends");
        assert_eq!(size(&kept), Some(CAP), "`.1` never outgrows the cap");
    }

    #[test]
    fn a_stop_before_any_step_loses_nothing_and_the_next_pass_rotates() {
        for stop in [Step::Copy, Step::Replace, Step::CatchUp, Step::Truncate] {
            let dir = tempfile::tempdir().unwrap();
            let (path, kept, part) = log(dir.path(), 3 * CAP as usize);
            let all = fs::read(&path).unwrap();
            let tail = &all[all.len() - CAP as usize / 2..];
            fs::write(&kept, b"the older half").unwrap();
            let stopped = rotate(&path, CAP, &mut |s| match s {
                s if s == stop => Err(io::Error::other("stopped")),
                _ => Ok(()),
            });
            assert_eq!(stopped.unwrap_err().to_string(), "stopped", "{stop:?}");
            assert_eq!(fs::read(&path).unwrap(), all, "{stop:?}: the log is whole");
            let held = fs::read(&kept).unwrap();
            match stop {
                Step::Copy | Step::Replace => assert_eq!(held, b"the older half", "{stop:?}"),
                Step::CatchUp | Step::Truncate => assert_eq!(held, tail, "{stop:?}"),
            }
            // what a crash in the copy leaves
            fs::write(&part, b"half a copy").unwrap();
            rotate(&path, CAP, &mut go).unwrap();
            assert_eq!(fs::read(&kept).unwrap(), tail, "{stop:?}");
            assert_eq!(size(&path), Some(0), "{stop:?}");
            assert!(!part.exists(), "{stop:?}");
        }
    }

    #[test]
    fn a_full_disk_frees_what_the_ring_drops_first() {
        let dir = tempfile::tempdir().unwrap();
        let cap = 256 * 1024;
        let (path, kept, part) = log(dir.path(), 4 * cap);
        let all = fs::read(&path).unwrap();
        let tail = &all[all.len() - cap / 2..];
        File::open(&path).unwrap().sync_all().unwrap();
        let blocks = fs::metadata(&path).unwrap().blocks();

        // no room at all: the log keeps its tail and its size, `.1` its older half
        fs::write(&kept, b"the older half").unwrap();
        let no_room = |s| match s {
            Step::Copy => Err(io::Error::from_raw_os_error(libc::ENOSPC)),
            _ => Ok(()),
        };
        let e = rotate(&path, cap as u64, &mut { no_room }).unwrap_err();
        assert!(full(&e), "{e}");
        assert!(fs::metadata(&path).unwrap().blocks() < blocks / 2);
        let now = fs::read(&path).unwrap();
        assert_eq!(now.len(), all.len());
        assert!(now.ends_with(tail));
        assert_eq!(fs::read(&kept).unwrap(), b"the older half");
        assert!(!part.exists(), "no half copy holds the last room");

        // room once that part is freed
        let mut tries = 0;
        rotate(&path, cap as u64, &mut |s| {
            tries += u32::from(s == Step::Copy);
            match s {
                Step::Copy if tries == 1 => no_room(s),
                _ => Ok(()),
            }
        })
        .unwrap();
        assert_eq!(tries, 2);
        assert_eq!(fs::read(&kept).unwrap(), tail);
        assert_eq!(size(&path), Some(0));
    }

    #[test]
    fn no_symlink_is_followed_and_only_regular_files_count() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        let secret = lines(2 * CAP as usize);
        fs::write(&victim, &secret).unwrap();
        let rings = Rings::new();
        *lock(&rings.max) = Some(CAP);

        // a log that is a symlink: not rotated, not counted, and said once what it names is over
        // the cap
        let [linked, quiet, null] = ["linked.log", "quiet.log", "null.log"].map(|name| {
            let log = dir.path().join(name);
            rings.record(&log);
            log
        });
        fs::write(dir.path().join("small"), b"a line\n").unwrap();
        symlink(&victim, &linked).unwrap();
        symlink(dir.path().join("small"), &quiet).unwrap();
        symlink("/dev/null", &null).unwrap();
        rings.on_pass(None);
        assert_eq!(rings.figure(dir.path()), Figure::default());
        assert!(!beside(&linked, KEPT).exists());
        assert!(rotate(&linked, CAP, &mut go).is_err(), "ELOOP");
        let said = |log: &Path| lock(&rings.opened)[log].clone();
        let line = said(&linked).expect("a log that grows uncapped is said");
        assert!(
            line.contains("linked.log") && line.contains("symlink"),
            "{line}"
        );
        assert_eq!((said(&quiet), said(&null)), (None, None));

        // symlinks at both names a rotation writes: replaced, their target untouched
        let (path, kept, part) = log(dir.path(), 2 * CAP as usize);
        symlink(&victim, &kept).unwrap();
        symlink(&victim, &part).unwrap();
        rings.record(&path);
        rings.on_pass(None);
        assert_eq!(size(&path), Some(0));
        assert_eq!(size(&kept), Some(CAP / 2), "a file of its own");
        assert_eq!(fs::read(&victim).unwrap(), secret);
    }

    #[test]
    fn the_figure_and_the_reserve_count_the_logs_that_exist() {
        const MIB: u64 = 1024 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let rings = Rings::new();
        assert_eq!(rings.figure(dir.path()).reserve(4 * MIB), MIB);
        for (name, n) in [("a.log", 10), ("b.log", 20)] {
            fs::write(dir.path().join(name), lines(n)).unwrap();
            rings.record(&dir.path().join(name));
            rings.record(&dir.path().join(name)); // a respawn
        }
        fs::write(dir.path().join("a.log.1"), lines(300)).unwrap();
        rings.record(&dir.path().join("removed.log"));
        fs::create_dir(dir.path().join("agent")).unwrap();
        fs::write(dir.path().join(EVENTS), lines(4000)).unwrap();
        fs::write(dir.path().join("unrecorded.log"), lines(50_000)).unwrap();
        let f = rings.figure(dir.path());
        let want = Figure {
            files: 2,
            bytes: 4330,
        };
        assert_eq!(f, want);
        assert_eq!(f.reserve(4 * MIB), 13 * MIB, "§4.2 item 3's arithmetic");
        assert_eq!(f.reserve(u64::MAX), u64::MAX, "no overflow");
        assert_eq!(rings.capped().len(), 3);
    }

    #[test]
    fn the_cap_is_the_setting_read_once_and_nothing_rotates_while_it_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let (path, kept, _) = log(dir.path(), 2 * CAP as usize);
        let rings = Rings::new();
        // no child's log: the settings are not read
        rings.on_pass(Some(&state));
        assert_eq!(*lock(&rings.max), None);

        // a path the read fails on (ENOTDIR): it may hold a larger cap
        rings.record(&path);
        fs::write(&state, b"").unwrap();
        rings.on_pass(Some(&state));
        assert!(lock(&rings.unread).is_some());
        assert!(!kept.exists());

        // no daemon, no setting: the default
        fs::remove_file(&state).unwrap();
        assert_eq!(rings.max_file_bytes(None), Ok(DEFAULT_LOG_MAX_FILE_BYTES));
        assert_eq!(*lock(&rings.max), None);

        fs::create_dir(&state).unwrap();
        settings::update(&state, |s| s.set_log_max_file_bytes(CAP)).unwrap();
        rings.on_pass(Some(&state));
        assert_eq!(size(&kept), Some(CAP / 2));
        settings::update(&state, |s| s.set_log_max_file_bytes(7)).unwrap();
        assert_eq!(rings.max_file_bytes(Some(&state)), Ok(CAP), "read once");
    }

    /// `settings::load` answers the defaults for an invalid file it could not move aside, but the
    /// file stands: the default cap would cut a log its cap allows, and stay after the repair.
    #[test]
    fn an_invalid_setting_file_that_stands_is_no_cap_and_its_repair_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        fs::create_dir(&state).unwrap();
        for n in 1..=1000 {
            fs::write(state.join(format!("storage.json.invalid-{n}")), b"").unwrap();
        }
        fs::write(settings::path(&state), b"{\"schema\":1,").unwrap();
        let (path, kept, _) = log(dir.path(), DEFAULT_LOG_MAX_FILE_BYTES as usize + 1);
        let rings = Rings::new();
        rings.record(&path);
        rings.on_pass(Some(&state));
        assert!(!kept.exists(), "not cut to the default");
        let e = lock(&rings.unread).clone().expect("said").to_string();
        assert!(e.contains("cannot be moved aside"), "{e}");

        let repaired = format!("{{\"schema\":1,\"logs\":{{\"max_file_bytes\":{CAP}}}}}");
        fs::write(settings::path(&state), repaired).unwrap();
        rings.on_pass(Some(&state));
        assert_eq!(
            size(&kept),
            Some(CAP / 2),
            "the human's cap, with no restart"
        );
    }

    #[test]
    fn a_failure_is_said_once_leaves_the_log_and_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let (path, kept, part) = log(dir.path(), 2 * CAP as usize);
        let rings = Rings::new();
        *lock(&rings.max) = Some(CAP);
        rings.record(&path);
        let said = || lock(&rings.opened).get(&path).cloned().flatten();
        fs::create_dir(&kept).unwrap();
        rings.on_pass(None);
        let line = said().expect("a directory at `.1`");
        assert!(line.contains("child.log is over its cap"), "{line}");
        rings.on_pass(None);
        rings.record(&path); // a respawn does not make it said again
        assert_eq!(said(), Some(line));
        assert_eq!(size(&path), Some(2 * CAP));
        assert!(!part.exists());

        fs::remove_dir(&kept).unwrap();
        rings.on_pass(None);
        assert_eq!((said(), size(&path)), (None, Some(0)));
        // its component's files were removed: no failure
        rings.report(&path, Err(ErrorKind::NotFound.into()));
        assert_eq!(said(), None);
    }
}
