//! Layer 8 row D16 (§13.2 "The lock"; §1 rule 1; §3 J2): `<root>/node/lock`, the one file that says
//! who may touch the stores.
//!
//! `111d` takes an exclusive `flock` on it at start, before any store opens, and holds the one
//! descriptor (`O_CLOEXEC`, so no child keeps the lock past the daemon) for its lifetime. The store
//! verbs take the same lock with [`try_take`]. Nobody waits: the loser is told who holds it. A
//! `111d` that starts while a verb runs exits with status 75 and "a store verb is running" (the arm
//! in `daemon/mod.rs`), and the unit restarts it after `RestartSec=5`; Layer 9 reads that status as
//! "a store verb held `node/lock`" (§3 J2), so a lock another `111d` holds is not reported that way.
//!
//! The file itself says nothing: it is created once (0600), never written, never removed. A `flock`
//! dies with its holder, so a file left by a crash or a power cut is a free lock. Only a refused
//! take reads `/proc` to name the holder; where `/proc` does not tell (another user's process,
//! Termux), each side keeps §13.2's answer.

use std::fmt;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// The lock's file name under the node-state store's directory (§13.2; §21 L1).
const FILE: &str = "lock";

/// The hold on `node/lock` (§13.2): dropping it, or the holder's death, releases the lock.
#[derive(Debug)]
pub struct NodeLock {
    _file: File,
}

/// Why the lock was not taken.
#[derive(Debug)]
pub enum LockError {
    /// A store verb holds it. For [`acquire`], also a holder `/proc` does not name: the daemon
    /// exits with status 75.
    Held,
    /// `111d` holds it. For [`try_take`], also a holder `/proc` does not name.
    NodeRuns,
    /// The lock file could not be created or opened, or is not a plain file.
    Io(io::Error),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockError::Held => f.write_str("a store verb is running"),
            LockError::NodeRuns => f.write_str("Stop the node first: sudo systemctl stop 111node"),
            LockError::Io(e) => write!(f, "node/lock: {e}"),
        }
    }
}

// No `source`: the text carries the cause, and `111` prints the whole chain.
impl std::error::Error for LockError {}

impl From<io::Error> for LockError {
    fn from(e: io::Error) -> Self {
        LockError::Io(e)
    }
}

/// `<root>/node/lock`.
pub fn path(root: &Path) -> PathBuf {
    root.join(crate::daemon::state::DIR).join(FILE)
}

/// Take the lock for the daemon's lifetime, without waiting (§13.2). [`LockError::Held`] is the
/// status 75 arm's; another `111d` on the same root is an error of its own.
pub fn acquire(root: &Path) -> Result<NodeLock, LockError> {
    take(root)?.map_err(|by| match by {
        Some(Holder::Daemon) => LockError::Io(io::Error::other("another 111 daemon holds it")),
        Some(Holder::Verb) | None => LockError::Held,
    })
}

/// Take the lock for one run of a store verb, without waiting (§13.2; rows L3, L6): refused while
/// `111d` or another verb holds it. Only the node user may: a `node/lock` another user created
/// would refuse the daemon at every start.
pub fn try_take(root: &Path) -> Result<NodeLock, LockError> {
    // SAFETY: geteuid(2) cannot fail and touches no memory.
    let euid = unsafe { libc::geteuid() };
    crate::daemon::updater::runs_as_node_user(&root.join("state"), euid)
        .map_err(io::Error::other)?;
    take(root)?.map_err(|by| match by {
        Some(Holder::Verb) => LockError::Held,
        Some(Holder::Daemon) | None => LockError::NodeRuns,
    })
}

/// A `111` process that holds the lock, by its subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    Daemon,
    Verb,
}

/// One non-blocking `flock` on the lock file: the hold, or who has it as far as `/proc` tells.
fn take(root: &Path) -> io::Result<Result<NodeLock, Option<Holder>>> {
    let file = open(&path(root))?;
    // SAFETY: `file` owns a valid open descriptor for this call's duration.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Ok(NodeLock { _file: file }));
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::WouldBlock {
        Ok(Err(holder(&file)))
    } else {
        Err(e)
    }
}

/// The lock file, created 0600 when absent (its directory 0700, §2.2 rule 1). A planted link or
/// anything but a plain file is refused, never followed.
fn open(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a plain file"));
    }
    Ok(file)
}

/// The `111` process that holds a `flock` on `file`: its pid from `/proc/locks`, its subcommand
/// from its command line.
fn holder(file: &File) -> Option<Holder> {
    let id = lock_id(file)?;
    let locks = std::fs::read_to_string("/proc/locks").ok()?;
    locks
        .lines()
        .filter_map(|line| holder_pid(line, &id))
        .find_map(|pid| subcommand(&std::fs::read(format!("/proc/{pid}/cmdline")).ok()?))
}

/// `file` as `/proc/locks` names it, `major:minor:inode`: another filesystem has the same inode
/// numbers. The device is the mount table's, since `stat` gives a btrfs subvolume's own.
fn lock_id(file: &File) -> Option<String> {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).ok()?;
    let mount = info.lines().find_map(|l| l.strip_prefix("mnt_id:"))?.trim();
    let table = std::fs::read("/proc/self/mountinfo").ok()?;
    let device = mount_device(&String::from_utf8_lossy(&table), mount)?;
    Some(format!("{device}:{}", file.metadata().ok()?.ino()))
}

/// The device of `mount` in a mount table (proc_pid_mountinfo(5): `id parent major:minor …`,
/// decimal), in the hex of `/proc/locks`.
fn mount_device(table: &str, mount: &str) -> Option<String> {
    let mut words = table
        .lines()
        .map(|line| line.split(' '))
        .find_map(|mut words| (words.next()? == mount).then_some(words))?;
    let (major, minor) = words.nth(1)?.split_once(':')?;
    let (major, minor): (u32, u32) = (major.parse().ok()?, minor.parse().ok()?);
    Some(format!("{major:02x}:{minor:02x}"))
}

/// The pid of a `/proc/locks` line (proc_locks(5)) that is a held `flock` on the file `id`; `None`
/// for a waiter (`->`), another lock type or another file.
fn holder_pid(line: &str, id: &str) -> Option<u32> {
    let mut words = line.split_ascii_whitespace().skip(1);
    if words.next()? != "FLOCK" {
        return None;
    }
    let pid = words.nth(2)?.parse().ok()?;
    (words.next()? == id).then_some(pid)
}

/// What a `/proc/<pid>/cmdline` runs: `111 daemon`, or a verb that takes this lock.
fn subcommand(cmdline: &[u8]) -> Option<Holder> {
    match cmdline.split(|b| *b == 0).nth(1)? {
        b"daemon" => Some(Holder::Daemon),
        b"store" | b"dataset" => Some(Holder::Verb),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, Command, Output, Stdio};
    use std::time::{Duration, Instant};

    /// A node root: `state/` is what names the node user.
    fn root() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("state")).unwrap();
        t
    }

    /// Set on the child processes below: what the child does.
    const ROLE: &str = "NODE111_TEST_LOCK_ROLE";

    /// Not a test by itself: the process the tests start on a root. `hold` takes the lock until its
    /// stdin closes; `start` runs the daemon's own entry, as `111 daemon` does.
    #[test]
    fn child() {
        let Ok(role) = std::env::var(ROLE) else {
            return;
        };
        if role == "hold" {
            let _held = try_take(&crate::util::paths::root()).unwrap();
            println!("\nheld");
            let _ = std::io::stdin().read(&mut [0u8]);
        } else if let Err(e) = crate::daemon::run() {
            eprintln!("111: {e:#}");
            std::process::exit(1);
        }
    }

    /// This test binary running [`child`] with `subcommand` as its first argument, where `111` has
    /// its own (with `--exact` it matches no test).
    fn spawn(root: &Path, role: &str, subcommand: &str) -> Child {
        Command::new(std::env::current_exe().unwrap())
            .args([subcommand, "daemon::storage::lock::tests::child"])
            .args(["--exact", "--nocapture"])
            .env(ROLE, role)
            .env("NODE111_ROOT", root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// A process that holds the lock, killed on drop.
    struct Holding(Child);

    impl Holding {
        fn start(root: &Path, subcommand: &str) -> Holding {
            let mut child = Holding(spawn(root, "hold", subcommand));
            let out = BufReader::new(child.0.stdout.take().unwrap());
            assert!(
                out.lines().any(|l| l.unwrap() == "held"),
                "the child did not take the lock"
            );
            child
        }
    }

    impl Drop for Holding {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// `111 daemon` on `root`, which must exit by itself. It is started only where the lock refuses
    /// it: one that ran would listen on this box.
    fn start_daemon(root: &Path) -> Output {
        assert!(acquire(root).is_err(), "a daemon would run");
        let mut child = spawn(root, "start", "daemon");
        let deadline = Instant::now() + Duration::from_secs(30);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the daemon started beside a held lock");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        child.wait_with_output().unwrap()
    }

    /// §13.2: a verb is refused while the node runs, with the text that says what to do; nothing
    /// waits, and the lock is free once its holder is killed: the file it leaves blocks nobody.
    #[test]
    fn a_second_taker_is_refused_until_the_holder_dies() {
        let t = root();
        let held = Holding::start(t.path(), "daemon");
        let e = try_take(t.path()).unwrap_err();
        assert!(matches!(e, LockError::NodeRuns), "{e:?}");
        assert_eq!(
            e.to_string(),
            "Stop the node first: sudo systemctl stop 111node"
        );
        let e = acquire(t.path()).unwrap_err().to_string();
        assert_eq!(e, "node/lock: another 111 daemon holds it");

        drop(held); // SIGKILL
        assert!(path(t.path()).is_file(), "the file stays");
        let lock = acquire(t.path()).unwrap();
        assert!(try_take(t.path()).is_err(), "one holder in one process too");
        drop(lock);
    }

    /// A verb beside another verb is told so, not sent to stop a node that does not run; a holder
    /// `/proc` cannot name gives each side §13.2's answer.
    #[test]
    fn the_refusal_names_the_holder_it_finds() {
        for (holder, by_verb, by_daemon) in [
            (
                "store",
                "a store verb is running",
                "a store verb is running",
            ),
            (
                "dataset",
                "a store verb is running",
                "a store verb is running",
            ),
            (
                "elsewhere",
                "Stop the node first: sudo systemctl stop 111node",
                "a store verb is running",
            ),
        ] {
            let t = root();
            let _held = Holding::start(t.path(), holder);
            assert_eq!(try_take(t.path()).unwrap_err().to_string(), by_verb);
            assert_eq!(acquire(t.path()).unwrap_err().to_string(), by_daemon);
        }
    }

    /// §13.2, §3 J2: a `111d` that starts while a store verb holds the lock exits with status 75
    /// and the message, with nothing written; beside another `111d` it does not claim a store verb.
    #[test]
    fn the_daemon_exits_75_while_a_store_verb_runs() {
        let t = root();
        let verb = Holding::start(t.path(), "store");
        let out = start_daemon(t.path());
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(75), "{err}");
        assert!(err.contains("a store verb is running"), "{err}");
        let names = |d: &Path| -> Vec<_> {
            let mut v: Vec<_> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(t.path()), ["node", "state"]);
        assert_eq!(names(&t.path().join("node")), ["lock"]);
        assert!(names(&t.path().join("state")).is_empty());
        drop(verb);

        let _node = Holding::start(t.path(), "daemon");
        let out = start_daemon(t.path());
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert_eq!(
            err.matches("another 111 daemon holds it").count(),
            1,
            "{err}"
        );
    }

    /// One descriptor, close-on-exec; an empty 0600 file in a 0700 directory.
    #[test]
    fn the_lock_file_is_private_empty_and_close_on_exec() {
        let t = root();
        let lock = acquire(t.path()).unwrap();
        // SAFETY: F_GETFD on a descriptor `lock` owns.
        let flags = unsafe { libc::fcntl(lock._file.as_raw_fd(), libc::F_GETFD) };
        assert!(flags & libc::FD_CLOEXEC != 0, "O_CLOEXEC");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&path(t.path())), 0o600);
        assert_eq!(mode(&t.path().join("node")), 0o700);
        assert_eq!(lock._file.metadata().unwrap().len(), 0);
    }

    /// A link at `node/lock` is refused on both sides, its target neither created nor locked; so is
    /// a directory or a pipe.
    #[test]
    fn a_link_or_another_file_type_is_refused() {
        let t = root();
        std::fs::create_dir(t.path().join("node")).unwrap();
        let at = path(t.path());
        let elsewhere = t.path().join("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, &at).unwrap();
        for exists in [false, true] {
            assert!(matches!(acquire(t.path()), Err(LockError::Io(_))));
            assert!(matches!(try_take(t.path()), Err(LockError::Io(_))));
            assert_eq!(elsewhere.exists(), exists);
            std::fs::write(&elsewhere, b"").unwrap();
        }
        std::fs::remove_file(&at).unwrap();
        std::fs::create_dir(&at).unwrap();
        assert!(matches!(acquire(t.path()), Err(LockError::Io(_))));
        std::fs::remove_dir(&at).unwrap();
        let c = std::ffi::CString::new(at.to_str().unwrap()).unwrap();
        // SAFETY: a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(matches!(acquire(t.path()), Err(LockError::Io(_))));
    }

    /// A verb run by another user than the node's (root with `sudo`) creates nothing: its 0600 file
    /// would refuse the daemon at every start.
    #[test]
    fn a_verb_run_by_another_user_creates_nothing() {
        let t = tempfile::tempdir().unwrap();
        assert!(matches!(try_take(t.path()), Err(LockError::Io(_))));
        let state = t.path().join("state");
        std::fs::create_dir(&state).unwrap();
        // Only root may give the directory away; elsewhere the missing `state/` above is the case.
        if std::os::unix::fs::chown(&state, Some(12345), None).is_ok() {
            assert!(matches!(try_take(t.path()), Err(LockError::Io(_))));
        }
        assert!(!t.path().join("node").exists());
    }

    #[test]
    fn a_proc_locks_line_names_the_holder_of_this_file_only() {
        let held = "12: FLOCK  ADVISORY  WRITE 4321 fe:00:1048577 0 EOF";
        assert_eq!(holder_pid(held, "fe:00:1048577"), Some(4321));
        for other in [
            "12: -> FLOCK  ADVISORY  WRITE 4322 fe:00:1048577 0 EOF",
            "13: POSIX  ADVISORY  WRITE 4321 fe:00:1048577 0 EOF",
            "14: FLOCK  ADVISORY  WRITE 4321 fe:00:577 0 EOF",
            "17: FLOCK  ADVISORY  WRITE 4321 00:2b:1048577 0 EOF",
            "15: FLOCK  ADVISORY  WRITE -1 fe:00:1048577 0 EOF",
            "16: FLOCK  ADVISORY",
            "",
        ] {
            assert_eq!(holder_pid(other, "fe:00:1048577"), None, "{other:?}");
        }
        let table =
            "29 1 254:0 / / rw - ext4 /dev/vda rw\n290 29 0:43 /x /a\\040b rw - tmpfs t rw\n";
        assert_eq!(mount_device(table, "29").as_deref(), Some("fe:00"));
        assert_eq!(mount_device(table, "290").as_deref(), Some("00:2b"));
        assert_eq!(mount_device(table, "2"), None);
        for (cmdline, holder) in [
            (&b"/usr/local/bin/111\0daemon\0"[..], Some(Holder::Daemon)),
            (b"111\0store\0export\0--out\0x\0", Some(Holder::Verb)),
            (b"111\0dataset\0add\0", Some(Holder::Verb)),
            (b"flock\0/var/lib/111/node/lock\0", None),
            (b"daemon\0", None),
            (b"", None),
        ] {
            assert_eq!(subcommand(cmdline), holder);
        }
    }
}
