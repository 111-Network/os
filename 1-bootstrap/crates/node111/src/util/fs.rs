//! Atomic filesystem primitives (tmp file + fsync + rename; fsync parent dir).

use anyhow::Context;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The exclusive `flock` of `file`, waited for no longer than `wait`: whoever can open the file can hold
/// it, for good. Let go when the last descriptor of this opening closes.
pub fn lock_within(file: &std::fs::File, wait: Duration) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    use std::os::fd::AsRawFd;
    let until = Instant::now() + wait;
    loop {
        // SAFETY: `file` owns a valid open descriptor for the whole call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        match Error::last_os_error() {
            e if e.kind() != ErrorKind::WouldBlock => return Err(e),
            _ if Instant::now() >= until => return Err(Error::other("it is in use")),
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Write `data` to `path` atomically with the given mode (e.g. 0o600).
///
/// The tmp file is created in the same directory with `O_EXCL` (never clobbers a
/// sibling), fsynced, then renamed over `path`; the parent directory is fsynced
/// after the rename so the change survives a crash. The final file's permission
/// bits are exactly `mode` (the process umask is overridden via `fchmod`).
pub fn atomic_write(path: &std::path::Path, data: &[u8], mode: u32) -> anyhow::Result<()> {
    atomic_write_owned(path, data, mode, None)
}

/// [`atomic_write`], and when `owner` is `Some((uid, gid))` the tmp file is
/// `fchown`ed through its open descriptor *before* the rename — never chown by
/// path afterwards (a path chown follows a symlink planted at `path`).
pub fn atomic_write_owned(
    path: &std::path::Path,
    data: &[u8],
    mode: u32,
    owner: Option<(u32, u32)>,
) -> anyhow::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("atomic_write: no file name in {}", path.display()))?;

    // O_EXCL tmpfile in the same directory; loop defeats PID/counter collisions.
    let pid = std::process::id();
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let (mut file, tmp_path) = loop {
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp: PathBuf = dir.join(format!(".{}.tmp-{pid}-{n}", file_name.to_string_lossy()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true) // O_EXCL
            .mode(mode)
            .open(&tmp)
        {
            Ok(f) => break (f, tmp),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).context(format!("atomic_write: create tmp for {}", path.display()))
            }
        }
    };

    // Inner closure so every failure path can unlink the tmpfile.
    let result = (|| -> anyhow::Result<()> {
        // fchmod defeats umask: final mode is exactly `mode`.
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::fchown(&file, Some(uid), Some(gid))?;
        }
        file.write_all(data)?;
        file.sync_all()?; // fsync file data + metadata before rename
        drop(file);
        std::fs::rename(&tmp_path, path)?;
        fsync_dir(dir)?; // fsync parent dir so the rename is durable
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path); // best-effort cleanup
    }
    result.with_context(|| format!("atomic_write {}", path.display()))
}

/// More than any settings, state or receipt file of ours holds ([`read_regular`]).
pub const SMALL_FILE_MAX: u64 = 1024 * 1024;

/// `umask 022` for this process and what it runs: root's directories and files stay readable by the
/// daemon's user whatever umask the operator's shell has. What must be closed sets its own mode.
pub fn daemon_readable_umask() {
    // SAFETY: umask(2) cannot fail and touches no memory.
    unsafe { libc::umask(0o022) };
}

/// Open the directory `path`; a link there is refused. Its entries are then reached through
/// [`fd_path`], whatever its owner does to the name meanwhile.
pub fn open_dir_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

/// The path of an open directory, for as long as `dir` is open.
pub fn fd_path(dir: &std::fs::File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

/// Read the regular file at `path`, whole or not at all: longer than `max` bytes is an error before it
/// is read. A link there is not followed and a FIFO or device is refused without waiting on it, so it is
/// safe on a path another user can write. The metadata is that of the bytes returned (one descriptor).
pub fn read_regular(path: &Path, max: u64) -> std::io::Result<(Vec<u8>, std::fs::Metadata)> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let bad = |what: &str| Err(std::io::Error::new(std::io::ErrorKind::InvalidData, what));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return bad("not a regular file");
    }
    let mut bytes = Vec::new();
    if meta.len() <= max {
        file.take(max + 1).read_to_end(&mut bytes)?;
    }
    if meta.len() > max || bytes.len() as u64 > max {
        return bad(&format!("longer than {max} bytes"));
    }
    Ok((bytes, meta))
}

/// fsync a directory (after renames inside it).
pub fn fsync_dir(path: &std::path::Path) -> anyhow::Result<()> {
    std::fs::File::open(path)
        .and_then(|f| f.sync_all())
        .with_context(|| format!("fsync_dir {}", path.display()))
}

/// Put the finished directory `tmp` at `dest`, beside it on one filesystem. Where `dest` exists the two
/// are exchanged in one step (`renameat2`, `RENAME_EXCHANGE`) and the old tree is removed afterwards, so
/// a crash at any point leaves a whole tree under `dest`: a symlink to it (`current`) never dangles. A
/// filesystem without the exchange gets two renames with nothing removed in between; the tree they move
/// aside keeps `tmp`'s name as its prefix, which the next stage's sweep takes.
pub fn replace_dir(tmp: &Path, dest: &Path) -> anyhow::Result<()> {
    replace_dir_with(tmp, dest, exchange)
}

fn replace_dir_with(
    tmp: &Path,
    dest: &Path,
    exchange: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> anyhow::Result<()> {
    let ctx = || format!("replace_dir {}", dest.display());
    let parent = dest.parent().with_context(ctx)?;
    if std::fs::symlink_metadata(dest).is_err() {
        std::fs::rename(tmp, dest).with_context(ctx)?;
        return fsync_dir(parent);
    }
    let old = match exchange(tmp, dest) {
        Ok(()) => tmp.to_path_buf(),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
            ) =>
        {
            let mut aside = tmp.as_os_str().to_owned();
            aside.push(".old");
            let aside = PathBuf::from(aside);
            std::fs::rename(dest, &aside).with_context(ctx)?;
            if let Err(e) = std::fs::rename(tmp, dest) {
                let _ = std::fs::rename(&aside, dest);
                return Err(e).with_context(ctx);
            }
            aside
        }
        Err(e) => return Err(e).with_context(ctx),
    };
    fsync_dir(parent)?;
    let _ = std::fs::remove_dir_all(old); // the replaced tree: nothing points at it any more
    Ok(())
}

/// `renameat2(…, RENAME_EXCHANGE)` by number: musl's libc has no wrapper for it.
fn exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
    let (a, b) = (c(a)?, c(b)?);
    // SAFETY: two NUL-terminated paths that outlive the call; the kernel only reads them.
    let r = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            RENAME_EXCHANGE,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// `linux/fs.h`.
const RENAME_EXCHANGE: libc::c_uint = 1 << 1;

/// Point the symlink `link` at `target`, replacing whatever is there but a directory, in one rename:
/// never a moment without it. As in [`atomic_write`], a temporary name that is taken is passed over:
/// others may write the directory (the node root is `node111`'s to make entries in).
pub fn replace_symlink(target: &Path, link: &Path) -> anyhow::Result<()> {
    let ctx = || format!("replace_symlink {}", link.display());
    let (parent, name) = link.parent().zip(link.file_name()).with_context(ctx)?;
    let mut n = 0u64;
    let tmp = loop {
        let pid = std::process::id();
        let tmp = parent.join(format!(".{}.tmp-{pid}-{n}", name.to_string_lossy()));
        match std::os::unix::fs::symlink(target, &tmp) {
            Ok(()) => break tmp,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e).with_context(ctx),
        }
    };
    if let Err(e) = std::fs::rename(&tmp, link) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(ctx);
    }
    fsync_dir(parent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A tree with one file `v` holding `text`.
    fn tree(at: &Path, text: &str) {
        std::fs::create_dir(at).unwrap();
        std::fs::write(at.join("v"), text).unwrap();
    }

    /// While a tree is replaced over and over, a reader through a symlink to it finds a whole one at
    /// every look: what `current` needs when the power goes at any point.
    #[test]
    fn a_replaced_dir_is_never_missing() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let (dest, current) = (dir.path().join("2026.01.01"), dir.path().join("current"));
        tree(&dest, "0");
        std::os::unix::fs::symlink(&dest, &current).unwrap();
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            let reader = s.spawn(|| {
                let mut missing = 0u32;
                while !done.load(Ordering::Relaxed) {
                    missing += u32::from(!current.join("v").exists());
                }
                missing
            });
            for n in 1..=400 {
                let tmp = dir.path().join(format!(".2026.01.01.tmp-{n}"));
                tree(&tmp, &n.to_string());
                replace_dir(&tmp, &dest).unwrap();
                assert_eq!(
                    std::fs::read_to_string(current.join("v")).unwrap(),
                    n.to_string()
                );
            }
            done.store(true, Ordering::Relaxed);
            assert_eq!(reader.join().unwrap(), 0, "`current` dangled");
        });
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2, "debris");
    }

    #[test]
    fn a_new_dir_is_renamed_into_place_and_a_missing_source_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (tmp, dest) = (dir.path().join(".r.tmp-1"), dir.path().join("r"));
        tree(&tmp, "one");
        replace_dir(&tmp, &dest).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("v")).unwrap(), "one");
        assert!(replace_dir(&tmp, &dest).is_err());
        assert_eq!(std::fs::read_to_string(dest.join("v")).unwrap(), "one");
    }

    /// A filesystem without the exchange: the same result and no debris; when the second rename fails
    /// the old tree is back under its name.
    #[test]
    fn without_the_exchange_two_renames_do_it_and_a_failure_puts_the_old_tree_back() {
        let refuse = |_: &Path, _: &Path| Err(std::io::Error::from_raw_os_error(libc::EINVAL));
        let dir = tempfile::tempdir().unwrap();
        let (tmp, dest) = (dir.path().join(".r.tmp-1"), dir.path().join("r"));
        tree(&dest, "old");
        assert!(
            replace_dir_with(&tmp, &dest, refuse).is_err(),
            "no such tmp"
        );
        assert_eq!(std::fs::read_to_string(dest.join("v")).unwrap(), "old");
        tree(&tmp, "new");
        replace_dir_with(&tmp, &dest, refuse).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("v")).unwrap(), "new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "debris");
    }

    #[test]
    fn a_symlink_is_replaced_over_a_file_a_link_and_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("111");
        for target in ["/a", "/b"] {
            replace_symlink(Path::new(target), &link).unwrap();
            assert_eq!(std::fs::read_link(&link).unwrap(), Path::new(target));
        }
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, b"an older binary").unwrap();
        replace_symlink(Path::new("/c"), &link).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("/c"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "debris");
    }

    #[test]
    fn unit_smoke_content_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("out.bin");
        atomic_write(&p, b"hello", 0o640).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"hello");
        assert_eq!(p.metadata().unwrap().permissions().mode() & 0o777, 0o640);
    }

    /// Lab finding 4: root reads files `node111` can plant. Each shape is refused at once (a FIFO
    /// nobody writes to would block a plain open for ever), and nothing is read through a link.
    #[test]
    fn read_regular_takes_a_bounded_regular_file_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let p = |name: &str| dir.path().join(name);
        std::fs::write(p("f"), b"12345").unwrap();
        assert_eq!(read_regular(&p("f"), 5).unwrap().0, b"12345");
        let long = read_regular(&p("f"), 4).unwrap_err();
        assert_eq!(long.to_string(), "longer than 4 bytes");
        std::os::unix::fs::symlink(p("f"), p("link")).unwrap();
        assert!(read_regular(&p("link"), 5).is_err());
        let fifo = std::ffi::CString::new(p("fifo").to_str().unwrap()).unwrap();
        // SAFETY: a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        for shape in ["fifo", ""] {
            let e = read_regular(&p(shape), 5).unwrap_err();
            assert_eq!(e.to_string(), "not a regular file", "{shape:?}");
        }
        let gone = read_regular(&p("none"), 5).unwrap_err();
        assert_eq!(gone.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn owned_write_replaces_a_planted_symlink_and_sets_owner() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        let p = dir.path().join("out.json");
        std::os::unix::fs::symlink(&victim, &p).unwrap();
        // our own uid/gid: fchown to them needs no privilege
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        atomic_write_owned(&p, b"new", 0o600, Some((uid, gid))).unwrap();
        let meta = std::fs::symlink_metadata(&p).unwrap();
        assert!(meta.file_type().is_file(), "the symlink itself is replaced");
        assert_eq!((meta.uid(), meta.gid()), (uid, gid));
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep", "target untouched");
    }
}
