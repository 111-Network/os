//! Who owns what under the node root (spec §On-disk layout: "ownership is the security boundary"). Root
//! owns the root directory, `releases/`, `current`, `cache/`, `receipt.json` and, in `state/`, the
//! probation journal and the floor; `node111` owns the rest. The root directory and `state/` are
//! `root:node111` 1775: the daemon creates its own entries there, and the sticky bit keeps it from
//! renaming or removing root's. No unit carries `StateDirectory=` (systemd would re-own the whole tree
//! for the unit's user), so this is the only place that sets it, on every `111 install`.
//!
//! The tree may already hold what `node111` wrote, so no step follows a link inside it: a directory is
//! opened `O_NOFOLLOW` and changed through its descriptor.

use crate::daemon::DaemonLayout;
use crate::util::fs::{fd_path, open_dir_nofollow, read_regular};
use anyhow::Context;
use std::fs::{File, Metadata};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

/// Directories of the root only root writes.
const ROOT_DIRS: [&str; 2] = ["releases", "cache"];
/// The files of `state/` only root writes.
const ROOT_STATE: [&str; 2] = ["update.json", "floor.json"];
/// `node111`'s own directories the installer makes.
const NODE_DIRS: [&str; 4] = ["state/staging", "identity", "rns", "venvs"];

/// `node111`'s uid and gid.
pub type Owner = (u32, u32);

fn is_root() -> bool {
    // SAFETY: geteuid(2) cannot fail and touches no memory.
    unsafe { libc::geteuid() == 0 }
}

/// Root's, and nobody else can write it: what root may run or act on. Always true for an ordinary user
/// (Termux, a test run), whose one uid owns the whole tree.
pub fn only_root_writes(meta: &Metadata) -> bool {
    !is_root() || (meta.uid() == 0 && meta.mode() & 0o022 == 0)
}

/// `dir` is a real directory, it and everything in it is [`only_root_writes`], and none of it is a link
/// (a release payload carries neither links nor devices).
pub fn only_root_writes_tree(dir: &Path) -> bool {
    let check = || -> std::io::Result<bool> {
        let top = std::fs::symlink_metadata(dir)?;
        if !top.is_dir() || !only_root_writes(&top) {
            return Ok(false);
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let meta = entry.metadata()?; // of the entry itself, a link is not followed
            let fine = if meta.is_dir() {
                only_root_writes_tree(&entry.path())
            } else {
                meta.is_file() && only_root_writes(&meta)
            };
            if !fine {
                return Ok(false);
            }
        }
        Ok(true)
    };
    check().unwrap_or(false)
}

/// Read a file of `state/` that only root writes (the journal, the floor), at most `max` bytes. `None`
/// when missing. As root, one that is not root's own is an error: `node111` can create a file of that
/// name while there is none, and root acts on what it says.
pub fn read_roots_file(path: &Path, max: u64) -> anyhow::Result<Option<Vec<u8>>> {
    match read_regular(path, max) {
        Ok((bytes, meta)) if only_root_writes(&meta) => Ok(Some(bytes)),
        Ok(_) => anyhow::bail!("{} is not a file only root can write", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Remove `path` whatever it is, never what a link points at.
pub fn discard(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Step 0, before anything in the tree is read: root's directories are root's again. What `node111`
/// could have written there is not trusted: a receipt, journal or floor that is not root's is dropped
/// (the stage step sets the floor from the verified manifest), a cache is dropped and downloaded again, and a
/// release is re-extracted by the stage step. `node` is `None` on a first install, before the user is.
///
/// `re_owned` ([`super::supervise::units_re_own_the_tree`]): the old units gave the whole tree to
/// `node111`, and back to root, at every start, so an owner does not tell who wrote a file. Everything
/// that is root's here then counts as written by `node111`.
pub fn claim(layout: &DaemonLayout, node: Option<Owner>, re_owned: bool) -> anyhow::Result<()> {
    std::fs::create_dir_all(&layout.root)?;
    shared_root(layout, node)?;
    for rel in NODE_DIRS {
        refuse_link(&layout.root.join(rel))?;
    }
    if re_owned {
        discard(&layout.root.join("cache"))?;
    }
    claim_cache(layout)?;
    let releases = layout.root.join("releases");
    hold(&releases)?;
    if re_owned {
        // a mode that is not [`only_root_writes`]: the stage step extracts it again, or drops it
        for entry in std::fs::read_dir(&releases)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                set(&entry.path(), 0, 0o775)?;
            }
        }
    }
    for rel in ROOT_DIRS {
        open_to_daemon(&layout.root.join(rel))?;
    }
    shared(&layout.state_dir(), node)?;
    // the flip replaces a link, or nothing
    let current = layout.current_release();
    if std::fs::symlink_metadata(&current).is_ok_and(|m| !m.is_symlink()) {
        discard(&current)?;
    }
    for name in ["receipt.json", "state/update.json", "state/floor.json"] {
        let path = layout.root.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if !re_owned && m.is_file() && only_root_writes(&m) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                eprintln!("111 install: {name} may not be what root wrote: dropped");
                discard(&path)?;
            }
        }
    }
    Ok(())
}

/// `go+rX` on what root has in `dir`: an install under a tight umask left it closed to the daemon.
/// Touches and enters only what root alone can write, so no entry is swapped for a link under the walk.
fn open_to_daemon(dir: &Path) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let meta = entry.metadata()?; // of the entry itself
        let ours = meta.is_dir() || (meta.is_file() && meta.nlink() == 1);
        if !ours || !only_root_writes(&meta) {
            continue;
        }
        let path = entry.path();
        let mode = meta.mode() & 0o7777;
        let open = mode | if mode & 0o100 == 0 { 0o044 } else { 0o055 };
        if open != mode {
            std::fs::set_permissions(&path, PermissionsExt::from_mode(open))
                .with_context(|| format!("chmod {}", path.display()))?;
        }
        if meta.is_dir() {
            open_to_daemon(&path)?;
        }
    }
    Ok(())
}

/// Root writes into a directory of `node111`'s only where it is one, not through a link to elsewhere.
pub fn refuse_link(path: &Path) -> anyhow::Result<()> {
    let link = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink());
    anyhow::ensure!(!link, "{} is a link: remove it", path.display());
    Ok(())
}

/// `cache/` is root's, and what is in it was only ever written by root.
pub fn claim_cache(layout: &DaemonLayout) -> anyhow::Result<()> {
    let cache = layout.root.join("cache");
    if std::fs::symlink_metadata(&cache).is_ok_and(|m| !only_root_writes(&m)) {
        eprintln!("111 install: cache/ was writable by others: dropped, it is downloaded again");
        discard(&cache)?;
    }
    hold(&cache)?;
    hold(&cache.join("packages"))
}

/// Step 7: `node111` gets its directories, and every other directory of the root and entry of `state/`
/// that is not root's own. Entries it cannot change are reported, not fatal (a foreign filesystem
/// mounted under `state/origin/` may refuse `chown`).
pub fn hand_over(layout: &DaemonLayout, node: Owner) -> anyhow::Result<()> {
    shared_root(layout, Some(node))?;
    shared(&layout.state_dir(), Some(node))?;
    make_node_dirs(layout)?;
    let state = layout.state_dir();
    let give_all = |dir: &Path, skip: &dyn Fn(&str, bool) -> bool| -> anyhow::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if skip(
                &entry.file_name().to_string_lossy(),
                entry.file_type()?.is_dir(),
            ) {
                continue;
            }
            if let Err(e) = give(&entry.path(), node) {
                eprintln!("111 install: {e:#}; the daemon may not be able to use it");
            }
        }
        Ok(())
    };
    // every entry the daemon makes in the root is a directory; `current` and `receipt.json` are not
    give_all(&layout.root, &|name, dir| {
        !dir || name == "state" || ROOT_DIRS.contains(&name)
    })?;
    // root's two files, and a write of them under way
    give_all(&state, &|name, _| {
        ROOT_STATE
            .iter()
            .any(|r| name == *r || name.starts_with(&format!(".{r}.")))
    })
}

/// [`NODE_DIRS`], `identity/` 0700 on every run (spec §Identity).
pub fn make_node_dirs(layout: &DaemonLayout) -> anyhow::Result<()> {
    for rel in NODE_DIRS {
        let path = layout.root.join(rel);
        let dir = open_dir(&path)?;
        if rel == "identity" {
            dir.set_permissions(PermissionsExt::from_mode(0o700))
                .with_context(|| format!("chmod {}", path.display()))?;
        }
    }
    Ok(())
}

/// A directory only root writes, made when missing. Holds for the time of a build in a directory of
/// `node111`'s too: root runs nothing out of a directory `node111` can write.
pub fn hold(path: &Path) -> anyhow::Result<()> {
    set(path, 0, 0o755)
}

/// The node root as [`shared`]. Its parent is root's, so here a link is the operator's (`/var/lib/111`
/// kept on another disk) and is followed.
fn shared_root(layout: &DaemonLayout, node: Option<Owner>) -> anyhow::Result<()> {
    let root = std::fs::canonicalize(&layout.root)
        .with_context(|| format!("resolve {}", layout.root.display()))?;
    shared(&root, node)
}

/// A directory of root's in which `node111` makes its own entries.
fn shared(path: &Path, node: Option<Owner>) -> anyhow::Result<()> {
    match node {
        Some((_, gid)) => set(path, gid, 0o1775),
        None => set(path, 0, 0o755),
    }
}

fn set(path: &Path, gid: u32, mode: u32) -> anyhow::Result<()> {
    let dir = open_dir(path)?;
    let run = || -> std::io::Result<()> {
        if is_root() {
            std::os::unix::fs::fchown(&dir, Some(0), Some(gid))?;
            // an ACL its former owner left would outlive the owner, and pass to what root makes here
            for name in [c"system.posix_acl_access", c"system.posix_acl_default"] {
                // SAFETY: an open descriptor and a NUL-terminated name. "No such attribute" and "not
                // supported" are the normal answers.
                unsafe { libc::fremovexattr(dir.as_raw_fd(), name.as_ptr()) };
            }
        }
        dir.set_permissions(PermissionsExt::from_mode(mode))
    };
    run().with_context(|| format!("own {}", path.display()))
}

/// Open the directory `path`, made when missing; a link there is refused.
fn open_dir(path: &Path) -> anyhow::Result<File> {
    if let Err(e) = std::fs::create_dir(path) {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(e).with_context(|| format!("create {}", path.display()));
        }
    }
    open_dir_nofollow(path)
        .with_context(|| format!("{} is not a directory of its own", path.display()))
}

/// Give `path` and everything in it to `node111`. No link is followed: the entries of a directory are
/// reached through its open descriptor, so a daemon that runs meanwhile cannot swap a directory for a
/// link under the walk. Goes on past an entry that fails and returns the first error.
pub fn give(path: &Path, node: Owner) -> anyhow::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()), // gone meanwhile
        m => m.with_context(|| format!("stat {}", path.display()))?,
    };
    let owned = (meta.uid(), meta.gid()) == node;
    if !meta.is_dir() {
        // a second name of a file may be root's own, elsewhere on this filesystem
        anyhow::ensure!(
            owned || meta.is_symlink() || meta.nlink() == 1,
            "{} has more than one name and is not node111's: left as it is",
            path.display()
        );
        if !owned {
            std::os::unix::fs::lchown(path, Some(node.0), Some(node.1))
                .with_context(|| format!("chown {}", path.display()))?;
        }
        return Ok(());
    }
    let dir = open_dir_nofollow(path).with_context(|| format!("open {}", path.display()))?;
    if !owned {
        std::os::unix::fs::fchown(&dir, Some(node.0), Some(node.1))
            .with_context(|| format!("chown {}", path.display()))?;
    }
    let inside = fd_path(&dir);
    let mut first = Ok(());
    for entry in std::fs::read_dir(&inside).with_context(|| format!("read {}", path.display()))? {
        let name = entry?.file_name();
        let given = give(&inside.join(&name), node)
            .with_context(|| format!("in {}", path.join(&name).display()));
        first = first.and(given);
    }
    first
}
