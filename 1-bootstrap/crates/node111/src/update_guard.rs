//! `111 update-guard` — root ExecStartPre before every daemon start. If a probation
//! journal is pending and has had its time without confirmed health: flip
//! `current` back, clear the failed state. The node can never be permanently dead
//! on a bad release (crash-before-READY, READY-but-503, torn payload).
//!
//! That time is counted on a clock nobody sets (`probation.rs`). A release whose daemon said that it was
//! green, a word the root helper has not taken yet, has it twice: a revert puts the stores back as they
//! were before the update.
//!
//! **The stores follow the release (Layer 8 §13.6 (3), §2.5).** A release that migrates a store keeps
//! it as `<file>.pre-v<K>` first (`mesh111`'s `store/copy.rs`), K the version it writes, and the first
//! release with the node-state store moves the agent's files under `agent/legacy-v0/`. The release
//! before reads neither, so the guard puts them back ([`put_back`]), on both ways back:
//!
//! - its own revert ([`revert_to`]), before the flip: every copy this build took, and the legacy files;
//! - at every start, whatever flipped `current` (the root helper reverts too): every copy of a version
//!   above the one this build writes, and, where this build has no node-state store, the legacy files.
//!
//! **A store goes aside whole.** `<file>` gets the second name `<file>.rolled-back-v<K>`, its `-shm` and
//! `-wal` move to it, and one rename puts the copy over `<file>`, which is never missing. Until that
//! rename the two names are one file: a guard that is cut leaves them so, and the next one, whatever
//! release it is of, first gives the store its WAL back and drops the second name. The clock may even
//! have gone back meanwhile (a board without one), and the release on probation then goes on with its
//! own store. Nothing is deleted but the `.tmp` of a copy cut short.
//!
//! **Root in `node111`'s directories.** They may hold anything, and change under the guard. A directory
//! is opened component by component without following a link and its entries are reached through the
//! descriptor; only a regular file is renamed, from one of those directories to one of them; no file
//! changes its owner, and a directory the guard makes gets its owner through its descriptor, before its
//! name. What is not so stays, is logged, and the daemon starts: what one start does is bounded too
//! ([`NAMES`], [`FILES`]), as the unit's start is.

use crate::calver::Calver;
use crate::daemon::fabric::FABRIC_DIR;
use crate::daemon::state;
use crate::daemon::state::legacy::{Kind, LEGACY_DIR, RING, RING_LEGACY};
use crate::daemon::storage::lock;
use crate::daemon::updater::stage::verify_tree;
use crate::daemon::DaemonLayout;
use crate::probation::{Journal, Now, Signal, UNHEARD_TIMES};
use crate::update_helper::{current_version, flip_current, flip_target, flippable};
use crate::util::fs::{fd_path, open_dir_nofollow};
use crate::util::run::Runner;
use mesh111::store as mesh_store;
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub struct GuardReport {
    /// Calver we reverted to, when a revert happened.
    pub reverted: Option<String>,
    /// Torn current payload detected (hash-check failed) with no probation open.
    pub torn_payload: bool,
}

/// The schema version of each store a build writes (Layer 8 §13.6 (3)); 0 for a store it does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writes {
    /// `fabric/store.db`.
    pub fabric: i64,
    /// `node/state.db`.
    pub node_state: i64,
}

impl Writes {
    /// This build's.
    pub const OURS: Writes = Writes {
        fabric: mesh_store::schema::SCHEMA_VERSION,
        node_state: state::schema::SCHEMA_VERSION,
    };
}

/// Revert to a previous release: put back what it reads, flip, clear the journal, reset-failed so the
/// service starts on the known-good release.
///
/// Every copy of this build's version and every legacy file goes back (§13.6 (3)): nothing here tells an
/// earlier release's from this one's, or what `previous` writes. So this rests on `111d` having deleted
/// those of the release before (§13.6 (2)), which it does only once that one was confirmed.
fn revert_to(
    layout: &DaemonLayout,
    runner: &dyn Runner,
    previous: &str,
    writes: Writes,
    report: &mut GuardReport,
) -> anyhow::Result<()> {
    // Before a store moves: under a release that stays, each start would put an older one in.
    flip_target(layout, previous)?;
    let calver = |v: &str| Calver::from_str(v).ok();
    // A damaged release can also give way to a newer one, and that one reads this one's stores.
    if current_version(layout).and_then(|c| calver(&c)) > calver(previous) {
        let reads = Writes {
            fabric: writes.fabric - 1,
            node_state: writes.node_state - 1,
        };
        put_back(&layout.root, reads, true);
    }
    flip_current(layout, previous)?;
    Journal::clear(&layout.state_dir().join("update.json"))?;
    let _ = runner.run("systemctl", &["reset-failed", "111node.service"]);
    report.reverted = Some(previous.to_string());
    Ok(())
}

/// Every message of the guard's; a name `node111` chose is given with `{:?}`.
fn say(what: std::fmt::Arguments<'_>) {
    eprintln!("111 update-guard: {what}");
}

/// §13.6 (3): the stores and files a build that reads up to `reads` finds as it left them. A store with
/// a `.pre-v<K>` above that goes aside and the copy takes its place; with `legacy`, the legacy files
/// (§2.5) go back too. A `.pre-v<K>.tmp` is deleted, and a set-aside that was cut is undone.
///
/// A start with none of these costs one `readdir` of `fabric/` and `node/`, and two `lstat`s. Nothing
/// moves while a store verb or a daemon holds `node/lock` (§13.2): the unit starts over and over while a
/// verb runs, and this is done at the start that finds it free.
fn put_back(root: &Path, reads: Writes, legacy: bool) {
    let mut stores = Vec::new();
    for (dir, file, reads) in [
        (FABRIC_DIR, mesh_store::DB_FILE, reads.fabric),
        (state::DIR, state::DB_FILE, reads.node_state),
    ] {
        match Store::find(root, dir, file, reads) {
            Ok(store) => stores.extend(store),
            Err(e) => say(format_args!("{dir}/ is left as it is: {e}")),
        }
    }
    let stands = |rel: &str| fs::symlink_metadata(root.join(rel)).is_ok();
    let legacy = legacy && (stands(LEGACY_DIR) || stands(RING_LEGACY));
    if stores.is_empty() && !legacy {
        return;
    }
    let _held = match hold_lock(root) {
        Ok(held) => held,
        Err(e) => {
            return say(format_args!(
                "node/lock: {e}: the stores are left as they are"
            ))
        }
    };
    for store in stores {
        store.settle();
    }
    if legacy {
        legacy_back(root);
    }
}

/// How long a held lock is waited for: a holder that just ended lets go within it (a child it was forking
/// has the lock too, until it runs its program), a store verb at work does not.
const LOCK_WAIT: Duration = Duration::from_secs(1);

/// `node/lock` for the time of the renames; `None` where no daemon has made it. Never made here: the
/// daemon could not open root's.
fn hold_lock(root: &Path) -> io::Result<Option<File>> {
    let Some(dir) = Dir::open(root, state::DIR)? else {
        return Ok(None);
    };
    let name = lock::path(root);
    let file = match dir.file(name.file_name().unwrap_or_default()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let until = Instant::now() + LOCK_WAIT;
    loop {
        // SAFETY: `file` owns a valid open descriptor for this call's duration.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(file));
        }
        match io::Error::last_os_error() {
            e if e.kind() != io::ErrorKind::WouldBlock => return Err(e),
            _ if Instant::now() >= until => return Err(io::Error::other("it is in use")),
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Before each change to a directory: the step a test ends the guard at, or fails.
fn step() -> io::Result<()> {
    #[cfg(test)]
    return tests::cut::step();
    #[cfg(not(test))]
    Ok(())
}

/// One of `node111`'s directories, open for as long as its entries are used.
struct Dir(File);

impl Dir {
    /// `root/<rel>`, no component of `rel` a link; `None` where one is missing.
    fn open(root: &Path, rel: &str) -> io::Result<Option<Dir>> {
        let mut names = rel.split('/');
        let first = Dir::at(&root.join(names.next().unwrap_or_default()))?;
        names.try_fold(first, |dir, name| match dir {
            Some(dir) => dir.sub(name),
            None => Ok(None),
        })
    }

    fn at(path: &Path) -> io::Result<Option<Dir>> {
        match open_dir_nofollow(path) {
            Ok(dir) => Ok(Some(Dir(dir))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn sub(&self, name: &str) -> io::Result<Option<Dir>> {
        Dir::at(&self.path(name))
    }

    /// The directory `name` of this one, made 0700 with this one's owner where it is missing. It has
    /// another name until it is `node111`'s: a guard that is cut leaves no `name` the daemon cannot read,
    /// which the next one would take as it stands.
    fn sub_or_made(&self, name: &str) -> io::Result<Dir> {
        let new = self.path(format!(".{name}.guard"));
        // Of a guard that was cut, also where the daemon has made `name` since.
        let _ = fs::remove_dir(&new);
        if let Some(dir) = self.sub(name)? {
            return Ok(dir);
        }
        step()?;
        fs::DirBuilder::new().mode(0o700).create(&new)?;
        let made = open_dir_nofollow(&new)?;
        let own = self.0.metadata()?;
        step()?;
        std::os::unix::fs::fchown(&made, Some(own.uid()), Some(own.gid()))?;
        made.sync_all()?;
        step()?;
        fs::rename(&new, self.path(name))?;
        // Its name on the disk, before a file moves into it.
        self.sync()?;
        Ok(Dir(made))
    }

    fn path(&self, name: impl AsRef<OsStr>) -> PathBuf {
        fd_path(&self.0).join(name.as_ref())
    }

    /// What `name` itself is; `None` where nothing is.
    fn stat(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Metadata>> {
        match fs::symlink_metadata(self.path(name)) {
            Ok(m) => Ok(Some(m)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The regular file `name`, open for reading; a link is not followed, a FIFO not waited on.
    fn file(&self, name: impl AsRef<OsStr>) -> io::Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(self.path(name))?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other(NOT_A_FILE));
        }
        Ok(file)
    }

    /// The regular file `name` to `new` in `to`, where nothing may stand.
    fn rename(&self, name: impl AsRef<OsStr>, to: &Dir, new: impl AsRef<OsStr>) -> io::Result<()> {
        let m = self.stat(&name)?.ok_or(io::ErrorKind::NotFound)?;
        if !m.is_file() {
            return Err(io::Error::other(NOT_A_FILE));
        }
        if to.stat(&new)?.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        step()?;
        fs::rename(self.path(name), to.path(new))
    }

    /// Whether the two names are one file.
    fn same(&self, a: &str, b: &str) -> io::Result<bool> {
        let id = |m: Metadata| (m.dev(), m.ino());
        let a = self.stat(a)?.map(id);
        Ok(a.is_some() && a == self.stat(b)?.map(id))
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        step()?;
        fs::remove_file(self.path(name))
    }

    fn sync(&self) -> io::Result<()> {
        step()?;
        self.0.sync_all()
    }
}

const NOT_A_FILE: &str = "not a regular file";

/// A second name one file has here and one of its companions, `-wal` last: a store without it is not
/// whole, one without its `-shm` is.
const COMPANIONS: [&str; 2] = ["-shm", "-wal"];

/// The most stores of one version kept aside.
const ASIDES: usize = 32;

/// The most names of one store one [`put_back`] acts on: a release leaves one copy, or the three files of one
/// cut short, and a cut guard one second name. More were planted, and each costs a start its `fsync`s.
const NAMES: usize = 16;

/// The most legacy files of one kind looked at in one start; the next one goes on.
const FILES: usize = 20_000;

/// A store's directory with something to do in it.
struct Store {
    dir: Dir,
    file: &'static str,
    /// The K of each `.pre-v<K>` to put back, the highest first: one that release K + 1 took of release
    /// K's store gives way to the one K took in turn.
    copies: Vec<u32>,
    /// What is left of copies cut short.
    cut: Vec<String>,
    /// `.rolled-back-v<K>` names of the file that is `file` still.
    halves: Vec<String>,
}

impl Store {
    /// One `readdir`; `None` where there is nothing to do. Over [`NAMES`] the store stays whole as it is:
    /// some of the copies put back would leave one of them, not the last release's, as the store.
    fn find(root: &Path, dir: &str, file: &'static str, reads: i64) -> io::Result<Option<Store>> {
        let Some(dir) = Dir::open(root, dir)? else {
            return Ok(None);
        };
        let (mut copies, mut cut, mut halves) = (Vec::new(), Vec::new(), Vec::new());
        for entry in fs::read_dir(fd_path(&dir.0))? {
            let name = entry?.file_name();
            let Some((name, rest)) = name.to_str().and_then(|n| Some((n, n.strip_prefix(file)?)))
            else {
                continue;
            };
            if let Some(k) = rest.strip_prefix(".pre-v") {
                let (k, tmp) = k
                    .split_once(".tmp")
                    .map_or((k, None), |(k, t)| (k, Some(t)));
                match (version(k), tmp) {
                    (Some(k), None) if i64::from(k) > reads => copies.push(k),
                    (Some(_), Some("" | "-wal" | "-shm")) => cut.push(name.to_string()),
                    _ => {}
                }
            } else if let Some(k) = rest.strip_prefix(".rolled-back-v") {
                if k.bytes().all(|b| b.is_ascii_digit()) && dir.same(file, name)? {
                    halves.push(name.to_string());
                }
            }
            if copies.len() + cut.len() + halves.len() > NAMES {
                let e = format!("over {NAMES} copies of {file}, more than releases leave");
                return Err(io::Error::other(e));
            }
        }
        copies.sort_unstable_by(|a, b| b.cmp(a));
        let idle = copies.is_empty() && cut.is_empty() && halves.is_empty();
        Ok((!idle).then_some(Store {
            dir,
            file,
            copies,
            cut,
            halves,
        }))
    }

    fn settle(&self) {
        for name in &self.cut {
            if let Err(e) = self.dir.remove(name) {
                say(format_args!("{name} stays: {e}"));
            }
        }
        for aside in &self.halves {
            if let Err(e) = self.undo(aside) {
                say(format_args!("{aside} stays: {e}"));
            }
        }
        for k in &self.copies {
            let copy = format!("{}.pre-v{k}", self.file);
            if let Err(e) = self.fit(&copy) {
                say(format_args!("{copy} is not put back: {e}"));
                continue;
            }
            match self.swap(*k, &copy) {
                Ok(aside) => say(format_args!(
                    "{copy} is {} again, the newer store is kept as {aside}",
                    self.file
                )),
                // The copies below it wait too: put back now, one would give way to this one later.
                Err(e) => return say(format_args!("{} stays, {copy} too: {e}", self.file)),
            }
        }
    }

    /// Whether `copy` can be the store: a regular file with bytes, the directory owner's (`node111`), made
    /// 0600. Only that user opens a store (`storage/lock.rs`), so a copy of another's is not one; and it is
    /// never given to `node111`, who may have linked a file of root's there and can take the name away
    /// before its links are counted.
    fn fit(&self, copy: &str) -> io::Result<()> {
        let file = self.dir.file(copy)?;
        let m = file.metadata()?;
        if m.uid() != self.dir.0.metadata()?.uid() {
            return Err(io::Error::other("another user's"));
        }
        if m.len() == 0 {
            return Err(io::Error::other("it is empty"));
        }
        if m.mode() & 0o7777 != 0o600 {
            file.set_permissions(Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    /// The store aside and `copy` in its place, or everything as it was. Returns the name it is kept
    /// under.
    fn swap(&self, k: u32, copy: &str) -> io::Result<String> {
        let (dir, file) = (&self.dir, self.file);
        let aside = self.free_name(k)?;
        // Missing where the daemon closed a damaged store (§13.7): only a WAL left of it moves.
        if let Some(live) = dir.stat(file)? {
            if !live.is_file() {
                return Err(io::Error::other(NOT_A_FILE));
            }
            step()?;
            fs::hard_link(dir.path(file), dir.path(&aside))?;
        }
        let swapped = self.companions(file, &aside).and_then(|()| {
            // On the disk first: the copy beside the other store's WAL is neither.
            dir.sync()?;
            step()?;
            fs::rename(dir.path(copy), dir.path(file))
        });
        if let Err(e) = swapped {
            if let Err(e) = self.undo(&aside) {
                say(format_args!("{aside} stays: {e}"));
            }
            return Err(e);
        }
        if let Err(e) = dir.sync() {
            say(format_args!("{file}: {e}"));
        }
        // A finished copy is one file; these are of a check of it that was cut.
        for suffix in COMPANIONS {
            let _ = fs::remove_file(dir.path(format!("{copy}{suffix}")));
        }
        Ok(aside)
    }

    /// A set-aside undone: the companions back to the store, then its second name gone.
    fn undo(&self, aside: &str) -> io::Result<()> {
        self.companions(aside, self.file)?;
        if self.dir.same(self.file, aside)? {
            self.dir.sync()?;
            self.dir.remove(aside)?;
        }
        Ok(())
    }

    /// The `-shm` and `-wal` of `from`, those there are, to `to`'s.
    fn companions(&self, from: &str, to: &str) -> io::Result<()> {
        for suffix in COMPANIONS {
            let (from, to) = (format!("{from}{suffix}"), format!("{to}{suffix}"));
            match self.dir.rename(from, &self.dir, to) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// `<file>.rolled-back-v<K>`, or while a store of version K is kept already (the user deletes them,
    /// nobody else) K with a zero, two zeros … before it: the readers of the name take digits.
    fn free_name(&self, k: u32) -> io::Result<String> {
        let digits = k.to_string().len();
        for width in digits..digits + ASIDES {
            let name = format!("{}.rolled-back-v{k:0width$}", self.file);
            let mut free = self.dir.stat(&name)?.is_none();
            for suffix in COMPANIONS {
                free = free && self.dir.stat(format!("{name}{suffix}"))?.is_none();
            }
            if free {
                return Ok(name);
            }
        }
        Err(io::Error::other("too many stores are kept aside"))
    }
}

/// The K of a name, as [`mesh_store::copy_before_migration`] writes it.
fn version(digits: &str) -> Option<u32> {
    let k = digits.parse::<u32>().ok()?;
    (k > 0 && k.to_string() == digits).then_some(k)
}

/// §2.5, §13.6 (3): the files of `agent/legacy-v0/` and the J7 ring back at their places. A file whose
/// place is taken stays where it is.
fn legacy_back(root: &Path) {
    if let Err(e) = agent_back(root) {
        say(format_args!("{LEGACY_DIR}/ stays: {e}"));
    }
    if let Err(e) = ring_back(root) {
        say(format_args!("{RING_LEGACY} stays: {e}"));
    }
}

fn agent_back(root: &Path) -> io::Result<()> {
    let (agent, name) = split(LEGACY_DIR);
    let Some(agent) = Dir::open(root, agent)? else {
        return Ok(());
    };
    let Some(kept) = agent.sub(name)? else {
        return Ok(());
    };
    // `Kind::ALL` has the decisions first: see `decision_waits`.
    for kind in Kind::ALL {
        if let Err(e) = kind_back(&agent, &kept, kind) {
            say(format_args!("{LEGACY_DIR}/{}/ stays: {e}", kind.sub()));
        }
    }
    // Gone unless something stays in it, so the next start has nothing to do.
    let _ = fs::remove_dir(agent.path(name));
    Ok(())
}

fn kind_back(agent: &Dir, kept: &Dir, kind: Kind) -> io::Result<()> {
    let Some(from) = kept.sub(kind.sub())? else {
        return Ok(());
    };
    let to = agent.sub_or_made(kind.sub())?;
    let (mut left, mut first) = (0u64, None);
    let mut entries = fs::read_dir(fd_path(&from.0))?;
    for entry in entries.by_ref().take(FILES) {
        let name = entry?.file_name();
        let moved = if kind == Kind::Proposal && decision_waits(agent, kept, &name)? {
            Err(io::Error::other("its decision's file stays"))
        } else {
            from.rename(&name, &to, &name)
        };
        if let Err(e) = moved {
            left += 1;
            first.get_or_insert((name, e));
        }
    }
    // The new names before the old ones' absence.
    to.sync()?;
    from.sync()?;
    match first {
        Some((name, e)) => Err(io::Error::other(format!("{left} files, {name:?}: {e}"))),
        None if entries.next().is_some() => Err(io::Error::other(format!(
            "{FILES} files are back, the next start goes on"
        ))),
        None => fs::remove_dir(kept.path(kind.sub())),
    }
}

/// Whether the decision of the proposal file `name` could not go back. The release before reads a
/// proposal decided only by the decision's file beside it, so the proposal waits with it: open, it
/// could be accepted and applied twice.
fn decision_waits(agent: &Dir, kept: &Dir, name: &OsStr) -> io::Result<bool> {
    let stands = |dir: &Dir| match dir.sub(Kind::Decision.sub())? {
        Some(dir) => dir.stat(name).map(|m| m.is_some()),
        None => Ok(false),
    };
    Ok(stands(kept)? && !stands(agent)?)
}

/// The directory and the name of a path under the root.
fn split(rel: &'static str) -> (&'static str, &'static str) {
    rel.rsplit_once('/').unwrap_or((".", rel))
}

/// `state/heal/legacy-v0.jsonl` to `state/heal/journal.jsonl`.
fn ring_back(root: &Path) -> io::Result<()> {
    let ((dir, kept), (_, ring)) = (split(RING_LEGACY), split(RING));
    let Some(heal) = Dir::open(root, dir)? else {
        return Ok(());
    };
    match heal.rename(kept, &heal, ring) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        moved => moved.and_then(|()| heal.sync()),
    }
}

/// One pass. Nothing in the tree stops the daemon from starting on the release `current` names: a
/// journal that is corrupt, or not root's own (the daemon can create one while there is none), is
/// refused, logged and dropped, and a revert that cannot be made is logged.
pub fn run_with(layout: &DaemonLayout, runner: &dyn Runner, now: impl Into<Now>) -> GuardReport {
    run_as(layout, runner, now, Writes::OURS)
}

/// [`run_with`] as the guard of a build that writes `writes`: a test's older or newer release.
pub fn run_as(
    layout: &DaemonLayout,
    runner: &dyn Runner,
    now: impl Into<Now>,
    writes: Writes,
) -> GuardReport {
    let now = now.into();
    let mut report = GuardReport::default();
    put_back(&layout.root, writes, writes.node_state == 0);
    let path = layout.state_dir().join("update.json");
    let journal = Journal::read(&path).unwrap_or_else(|e| {
        eprintln!("111 update-guard: probation journal refused and dropped: {e:#}");
        if let Err(e) = crate::install::layout::discard(&path) {
            eprintln!("111 update-guard: {} stays: {e}", path.display());
        }
        None
    });
    let revert = |previous: &str, report: &mut GuardReport| {
        if let Err(e) = revert_to(layout, runner, previous, writes, report) {
            eprintln!("111 update-guard: not reverted, the daemon starts on `current`: {e:#}");
        }
    };

    if let Some(mut j) = journal.filter(Journal::open) {
        let read = j.clone();
        if j.start(&now) {
            if let Err(e) = j.write(&path) {
                // Not counted, so the next start could not tell: the wall clock then says it.
                say(format_args!("this boot is not counted: {e:#}"));
                j = read;
            }
        }
        if j.previous.is_empty() || !j.over(&now, 1) {
            return report;
        }
        let says = |signal: Signal| signal.says(&layout.state_dir(), &j.version);
        if says(Signal::Confirmed) && !says(Signal::Revert) && !j.over(&now, UNHEARD_TIMES) {
            say(format_args!(
                "{} stays: its daemon says that it is healthy, and `111 update-helper` has not taken its word yet",
                j.version
            ));
            return report;
        }
        // Crash-before-READY: probation expired unconfirmed.
        if j.decide() {
            if let Err(e) = j.write(&path) {
                say(format_args!("the revert is not written down: {e:#}"));
            }
        }
        revert(&j.previous, &mut report);
        return report;
    }

    // No probation open (no journal, or one that ended: it stays as a tombstone): torn-payload
    // check on the current release (startup hash-check → flip to N-1, spec §Updates), to one that
    // is whole itself, so that two damaged releases are not exchanged at every start.
    if let Some(current) = current_version(layout) {
        let tree = layout.current_release();
        if tree.join("share/payload.manifest").exists() && verify_tree(&tree).is_err() {
            report.torn_payload = true;
            // newest release that is NOT the current one
            let previous = flippable(layout)
                .into_iter()
                .map(|v| v.to_string())
                .filter(|v| *v != current)
                .find(|v| verify_tree(&layout.root.join("releases").join(v)).is_ok());
            if let Some(previous) = previous {
                revert(&previous, &mut report);
            }
        }
    }
    report
}

/// Production entry (`111 update-guard`, root ExecStartPre). Always succeeds: a failed
/// `ExecStartPre=` would keep the daemon from starting.
pub fn run() -> anyhow::Result<()> {
    let layout = DaemonLayout {
        root: crate::util::paths::root(),
        etc: PathBuf::from("/etc/111"),
    };
    let report = run_with(&layout, &crate::util::run::SystemRunner, Now::read());
    let why = if report.torn_payload {
        "the release `current` names is damaged"
    } else {
        "probation expired unconfirmed"
    };
    match &report.reverted {
        Some(to) => eprintln!("111 update-guard: {why} — reverted to {to}"),
        None if report.torn_payload => {
            eprintln!("111 update-guard: {why}, and no whole one is kept")
        }
        None => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! The guard cut, and failed, at every step it takes, on both ways back. The stores are plain files
    //! here: the guard never opens one. Real ones, and what `node111` can plant, are in
    //! `tests/update_guard_store.rs`.

    use super::*;
    use crate::probation::{Awake, PROBATION_SECS};
    use crate::testkit::MockRunner;
    use crate::util::run::Output;
    use std::collections::BTreeMap;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    /// The test fault point: what the guard meets at its n-th [`step`](super::step).
    pub(super) mod cut {
        use std::cell::Cell;

        #[derive(Clone, Copy, Debug, PartialEq)]
        pub enum How {
            /// The guard ends there and undoes nothing, as at a power cut.
            Kill,
            /// The step fails (`EIO`), the ones after it do not.
            Fail,
        }

        thread_local! {
            static AT: Cell<Option<(usize, How)>> = const { Cell::new(None) };
        }

        pub fn arm(at: usize, how: How) {
            AT.set(Some((at, how)));
        }

        /// Whether the armed step was not reached.
        pub fn disarm() -> bool {
            AT.take().is_some()
        }

        pub fn step() -> std::io::Result<()> {
            let Some((at, how)) = AT.take() else {
                return Ok(());
            };
            match how {
                _ if at > 0 => {
                    AT.set(Some((at - 1, how)));
                    Ok(())
                }
                How::Kill => std::panic::resume_unwind(Box::new("cut")),
                How::Fail => Err(std::io::Error::from_raw_os_error(libc::EIO)),
            }
        }
    }
    use cut::How;

    const OLD: &str = "2026.10.01";
    const NEW: &str = "2026.10.12";
    const DEADLINE: u64 = 1_760_000_600;
    /// What the new release writes, and the one before it: it has no node-state store.
    const N: Writes = Writes {
        fabric: 6,
        node_state: 2,
    };
    const BEFORE: Writes = Writes {
        fabric: 5,
        node_state: 0,
    };

    /// Each store as the new release left it: the file, its WAL, its index, the copy.
    const STORES: [(&str, u32); 2] = [("fabric/store.db", 6), ("node/state.db", 2)];
    /// Each legacy file: its place, and where the import keeps it.
    const LEGACY: [(&str, &str); 6] = [
        (
            "agent/decisions/p1.json",
            "agent/legacy-v0/decisions/p1.json",
        ),
        (
            "agent/proposals/p1.json",
            "agent/legacy-v0/proposals/p1.json",
        ),
        (
            "agent/proposals/p2.json",
            "agent/legacy-v0/proposals/p2.json",
        ),
        ("agent/tasks/t1.json", "agent/legacy-v0/tasks/t1.json"),
        (
            "agent/conversations/c1.jsonl",
            "agent/legacy-v0/conversations/c1.jsonl",
        ),
        ("state/heal/journal.jsonl", "state/heal/legacy-v0.jsonl"),
    ];

    struct Node(tempfile::TempDir);

    impl Node {
        /// The new release on probation, both stores migrated and in use, the legacy files imported.
        fn on_probation() -> Node {
            let node = Node(tempfile::tempdir().unwrap());
            for release in [OLD, NEW] {
                fs::create_dir_all(node.at("releases").join(release)).unwrap();
            }
            flip_current(&node.layout(), NEW).unwrap();
            node.journal(true);
            for (store, k) in STORES {
                for (suffix, what) in [
                    ("", "the new store"),
                    ("-wal", "its WAL"),
                    ("-shm", "its index"),
                    (&format!(".pre-v{k}"), "the old store"),
                ] {
                    node.write(&format!("{store}{suffix}"), &format!("{store}: {what}"));
                }
            }
            for (place, kept) in LEGACY {
                node.write(kept, place);
            }
            node.write("node/lock", "");
            node.given();
            node
        }

        /// As root, what `node111` owns on a real node is another user's, as there.
        fn given(&self) {
            // SAFETY: geteuid(2) cannot fail and touches no memory.
            if unsafe { libc::geteuid() } == 0 {
                for top in ["fabric", "node", "agent", "state/heal"] {
                    crate::install::layout::give(&self.at(top), (65534, 65534)).unwrap();
                }
            }
        }

        /// Each of the agent's directories is its owner's, or not there: the daemon cannot read root's,
        /// and the next guard takes it as it is. (Seen as root only.)
        fn agents(&self, what: &str) {
            let uid = fs::metadata(self.at("agent")).unwrap().uid();
            for kind in Kind::ALL {
                if let Ok(m) = fs::symlink_metadata(self.at("agent").join(kind.sub())) {
                    assert_eq!(m.uid(), uid, "{what}: agent/{}", kind.sub());
                }
            }
        }

        /// As the root helper leaves it when it reverts: flipped, the journal a tombstone.
        fn flipped_back() -> Node {
            let node = Node::on_probation();
            flip_current(&node.layout(), OLD).unwrap();
            node.journal(false);
            node
        }

        fn journal(&self, pending: bool) {
            fs::create_dir_all(self.at("state")).unwrap();
            Journal {
                schema: 1,
                pending,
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
            self.0.path().join(rel)
        }

        fn write(&self, rel: &str, text: &str) {
            fs::create_dir_all(self.at(rel).parent().unwrap()).unwrap();
            fs::write(self.at(rel), text).unwrap();
        }

        fn read(&self, rel: &str) -> Option<String> {
            fs::read_to_string(self.at(rel)).ok()
        }

        fn layout(&self) -> DaemonLayout {
            DaemonLayout {
                root: self.0.path().to_path_buf(),
                etc: self.at("etc"),
            }
        }

        /// The guard of the release `current` names.
        fn guard(&self, now: impl Into<Now>) -> GuardReport {
            let writes = match current_version(&self.layout()).as_deref() {
                Some(NEW) => N,
                _ => BEFORE,
            };
            let out = Output {
                status: 0,
                stdout: String::new(),
                stderr: String::new(),
            };
            let runner = MockRunner::new(vec![("systemctl reset-failed 111node.service", out)]);
            run_as(&self.layout(), &runner, now, writes)
        }

        /// Every file under the three trees by its text, each file once however many names it has.
        fn texts(&self) -> BTreeMap<String, usize> {
            let mut seen = std::collections::BTreeSet::new();
            let mut texts = BTreeMap::new();
            let mut dirs = vec![
                self.at("fabric"),
                self.at("node"),
                self.at("agent"),
                self.at("state/heal"),
            ];
            while let Some(dir) = dirs.pop() {
                for e in fs::read_dir(dir).unwrap() {
                    let path = e.unwrap().path();
                    let m = fs::symlink_metadata(&path).unwrap();
                    if m.is_dir() {
                        dirs.push(path);
                    } else if seen.insert(m.ino()) {
                        *texts.entry(fs::read_to_string(path).unwrap()).or_default() += 1;
                    }
                }
            }
            texts
        }

        /// What a daemon that starts now finds: each store with its own WAL or, the copy, with none,
        /// and no proposal without its decision.
        fn usable(&self, what: &str) {
            for (store, _) in STORES {
                let live = self
                    .read(store)
                    .unwrap_or_else(|| panic!("{what}: no {store}"));
                let wal = self.read(&format!("{store}-wal"));
                if live.ends_with("the new store") {
                    assert_eq!(
                        wal.as_deref(),
                        Some(&*format!("{store}: its WAL")),
                        "{what}"
                    );
                } else {
                    assert_eq!(
                        (live.ends_with("the old store"), wal),
                        (true, None),
                        "{what}"
                    );
                }
            }
            let ([(decision, _), (proposal, _), ..], exists) =
                (LEGACY, |rel: &str| self.at(rel).exists());
            assert!(
                exists(decision) || !exists(proposal),
                "{what}: it reads open"
            );
        }

        /// The release before runs on the stores and files it left; the newer stores are kept whole.
        fn reverted(&self, what: &str) {
            assert_eq!(
                current_version(&self.layout()).as_deref(),
                Some(OLD),
                "{what}"
            );
            for (store, k) in STORES {
                let dir = self.at(store).parent().unwrap().to_path_buf();
                let mut names: Vec<_> = fs::read_dir(dir)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .filter(|n| n != "lock")
                    .collect();
                names.sort();
                let file = store.split_once('/').unwrap().1;
                let aside = format!("{file}.rolled-back-v{k}");
                assert_eq!(
                    names,
                    [
                        file.into(),
                        aside.clone(),
                        format!("{aside}-shm"),
                        format!("{aside}-wal")
                    ],
                    "{what}"
                );
                for (name, text) in [
                    ("", "the old store"),
                    (&*format!(".rolled-back-v{k}"), "the new store"),
                    (&*format!(".rolled-back-v{k}-wal"), "its WAL"),
                ] {
                    let got = self.read(&format!("{store}{name}"));
                    assert_eq!(got, Some(format!("{store}: {text}")), "{what}: {name}");
                }
            }
            for (place, kept) in LEGACY {
                assert_eq!(self.read(place).as_deref(), Some(place), "{what}");
                assert!(!self.at(kept).exists(), "{what}");
            }
            assert!(
                !self.at(LEGACY_DIR).exists(),
                "{what}: nothing for the next start"
            );
            let kinds = fs::read_dir(self.at("agent")).unwrap().count();
            assert_eq!(kinds, Kind::ALL.len(), "{what}: nothing else is left");
            self.agents(what);
        }
    }

    type Way = fn() -> Node;
    /// The guard's own revert of an expired probation, and the start after the root helper's.
    const WAYS: [(&str, Way); 2] = [
        ("the guard's revert", Node::on_probation),
        ("the helper's revert", Node::flipped_back),
    ];

    /// §13.6 (3), a power cut between any two steps: nothing is lost, `store.db` is never missing, and
    /// the next guard ends it. Where the clock went back before the deadline meanwhile (a board without
    /// one), the release on probation starts on a whole store of its own, or on the copy.
    #[test]
    fn a_guard_cut_at_any_step_loses_nothing_and_the_next_one_ends_it() {
        for (way, node) in WAYS {
            for back in [false, true] {
                let mut steps = 0;
                loop {
                    let node = node();
                    let what = format!("{way}, cut at step {steps}, the clock back: {back}");
                    let all = node.texts();
                    cut::arm(steps, How::Kill);
                    let cut = catch_unwind(AssertUnwindSafe(|| node.guard(DEADLINE + 1)));
                    if cut::disarm() {
                        cut.unwrap_or_else(|_| panic!("{what}: not reached, yet ended"));
                        node.reverted(&what);
                        break;
                    }
                    assert!(cut.is_err(), "{what}");
                    assert_eq!(node.texts(), all, "{what}");
                    for (store, _) in STORES {
                        assert!(node.at(store).exists(), "{what}: {store} is missing");
                    }
                    node.agents(&what);
                    if back {
                        node.guard(DEADLINE - 1);
                        node.usable(&what);
                        assert_eq!(node.texts(), all, "{what}");
                    }
                    node.guard(DEADLINE + 1);
                    node.reverted(&what);
                    assert_eq!(node.texts(), all, "{what}");
                    steps += 1;
                }
                assert!(steps > 20, "{way}: {steps} steps");
            }
        }
    }

    /// The same cut, and the next start is the next boot's: the revert goes on there, and is not a new
    /// chance for the release on stores that are half put back. Nor does its daemon's word stop it.
    #[test]
    fn a_revert_that_was_cut_goes_on_in_the_next_boot() {
        let at = |boot: &str, mono_s: u64| Now {
            epoch: 0,
            awake: Some(Awake {
                boot_id: boot.into(),
                mono_s,
            }),
        };
        let mut steps = 0;
        loop {
            let node = Node::on_probation();
            let what = format!("cut at step {steps}");
            let path = node.layout().state_dir().join("update.json");
            Journal::begin(NEW, OLD, &at("a", 9)).write(&path).unwrap();
            let all = node.texts();
            cut::arm(steps, How::Kill);
            let cut = catch_unwind(AssertUnwindSafe(|| {
                node.guard(at("a", 10 + PROBATION_SECS))
            }));
            if cut::disarm() {
                break;
            }
            assert!(cut.is_err(), "{what}");
            Signal::Confirmed
                .send(&node.layout().state_dir(), NEW, "")
                .unwrap();
            node.guard(at("b", 5));
            node.reverted(&what);
            assert_eq!(node.texts(), all, "{what}");
            steps += 1;
        }
        assert!(steps > 20, "{steps} steps");
    }

    /// A step that fails (a bad sector, a full disk) leaves what a daemon can start on, and the next
    /// start does the rest, with the guard of the release that is current by then.
    #[test]
    fn a_step_that_fails_leaves_whole_stores_and_the_next_start_goes_on() {
        for (way, node) in WAYS {
            for step in 0.. {
                let node = node();
                let what = format!("{way}, step {step} fails");
                let all = node.texts();
                cut::arm(step, How::Fail);
                node.guard(DEADLINE + 1);
                if cut::disarm() {
                    assert!(step > 20, "{way}: {step} steps");
                    break;
                }
                assert_eq!(
                    current_version(&node.layout()).as_deref(),
                    Some(OLD),
                    "{what}"
                );
                assert_eq!(node.texts(), all, "{what}");
                node.usable(&what);
                // The daemon runs in between, and makes the directories it misses.
                for kind in Kind::ALL {
                    fs::create_dir_all(node.at("agent").join(kind.sub())).unwrap();
                }
                node.given();
                node.guard(DEADLINE + 1);
                node.reverted(&what);
            }
        }
    }

    /// Two releases that migrated one after the other, then a flip past both: each copy goes back in
    /// turn, the highest first, and every store is kept. A name that is taken is never written over.
    #[test]
    fn copies_of_two_releases_go_back_in_turn_and_a_taken_name_is_kept() {
        let node = Node::flipped_back();
        node.write("fabric/store.db.pre-v7", "fabric/store.db: the store of v6");
        for name in ["rolled-back-v6", "rolled-back-v06-wal"] {
            node.write(&format!("fabric/store.db.{name}"), name);
        }
        node.given();
        for _ in 0..3 {
            node.guard(DEADLINE + 1);
            for (name, text) in [
                ("", "the old store"),
                (".rolled-back-v006", "the store of v6"),
                (".rolled-back-v7", "the new store"),
                (".rolled-back-v7-wal", "its WAL"),
            ] {
                let got = node.read(&format!("fabric/store.db{name}"));
                assert_eq!(got, Some(format!("fabric/store.db: {text}")), "{name}");
            }
            for name in ["rolled-back-v6", "rolled-back-v06-wal"] {
                let got = node.read(&format!("fabric/store.db.{name}"));
                assert_eq!(got.as_deref(), Some(name));
            }
        }
    }

    /// Names `node111` planted cost a start nothing: over [`NAMES`] of them (copies, copies cut short,
    /// second names of the store) that store stays as it is, on both ways; the release goes back, with
    /// the other store and the legacy files. As many as that are still put back, the lowest last.
    #[test]
    fn a_store_with_more_copies_than_releases_leave_stays_as_it_is() {
        let names = |node: &Node| fs::read_dir(node.at("fabric")).unwrap().count();
        let live = |node: &Node| node.read("fabric/store.db").unwrap();
        for (way, node) in WAYS {
            for kind in ["a copy", "cut short", "a second name"] {
                let node = node();
                for i in 0..=NAMES {
                    match kind {
                        "a copy" => node.write(&format!("fabric/store.db.pre-v{}", 7 + i), "x"),
                        "cut short" => {
                            node.write(&format!("fabric/store.db.pre-v{}.tmp", 7 + i), "x")
                        }
                        _ => {
                            let second = node.at(&format!("fabric/store.db.rolled-back-v{i}"));
                            fs::hard_link(node.at("fabric/store.db"), second).unwrap();
                        }
                    }
                }
                node.given();
                let (what, there) = (format!("{way}: {kind}"), names(&node));
                for _ in 0..2 {
                    node.guard(DEADLINE + 1);
                    assert_eq!(names(&node), there, "{what}");
                    assert_eq!(live(&node), "fabric/store.db: the new store", "{what}");
                }
                assert_eq!(current_version(&node.layout()).as_deref(), Some(OLD));
                let state = node.read("node/state.db");
                assert_eq!(state.as_deref(), Some("node/state.db: the old store"));
                assert!(node.at("agent/proposals/p2.json").exists(), "{what}");
            }
            let node = node();
            for k in 7..6 + NAMES {
                node.write(&format!("fabric/store.db.pre-v{k}"), "x");
            }
            node.given();
            node.guard(DEADLINE + 1);
            assert_eq!(live(&node), "fabric/store.db: the old store", "{way}");
        }
    }

    /// One start looks at [`FILES`] legacy files of a kind, the next one goes on; until its decision is
    /// back, a proposal waits.
    #[test]
    fn more_legacy_files_than_one_start_moves_go_back_over_the_next_ones() {
        let count = |node: &Node, rel: &str| fs::read_dir(node.at(rel)).map_or(0, |d| d.count());
        for (way, node) in WAYS {
            let node = node();
            for i in 0..FILES + 4 {
                for kind in ["decisions", "proposals"] {
                    fs::write(node.at(&format!("agent/legacy-v0/{kind}/x{i}.json")), "").unwrap();
                }
            }
            node.given();
            node.guard(DEADLINE + 1);
            let first = count(&node, "agent/decisions");
            assert_eq!(first, FILES, "{way}: one start");
            for e in fs::read_dir(node.at("agent/proposals")).unwrap() {
                let name = e.unwrap().file_name();
                let decided = node.at("agent/decisions").join(&name).exists();
                assert!(decided || name == "p2.json", "{way}: {name:?} reads open");
            }
            for _ in 0..2 {
                node.guard(DEADLINE + 1);
            }
            assert_eq!(count(&node, "agent/decisions"), FILES + 5, "{way}");
            assert_eq!(count(&node, "agent/proposals"), FILES + 6, "{way}");
            node.reverted(way);
        }
    }

    /// Nothing to put back: nothing is written, whichever release starts. (`step` counts the writes.)
    #[test]
    fn a_start_with_nothing_to_put_back_changes_nothing() {
        for (now, writes) in [(DEADLINE - 1, N), (DEADLINE - 1, BEFORE)] {
            let node = Node::on_probation();
            fs::remove_dir_all(node.at("agent")).unwrap();
            fs::remove_dir_all(node.at("state/heal")).unwrap();
            for (store, k) in STORES {
                if writes == BEFORE {
                    fs::remove_file(node.at(&format!("{store}.pre-v{k}"))).unwrap();
                }
                node.write(&format!("{store}.rolled-back-v{k}"), "an older one");
            }
            let runner = MockRunner::new(Vec::<(String, Output)>::new());
            cut::arm(0, How::Kill);
            run_as(&node.layout(), &runner, now, writes);
            assert!(cut::disarm(), "{writes:?}");
        }
    }
}
