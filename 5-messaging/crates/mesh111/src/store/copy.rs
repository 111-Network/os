//! Layer 8 (§13.6 (1); §17 "A store swapped at rollback"): the migration copy
//! (amends L5 §10.3, additive).
//!
//! Before a store whose `user_version` is above 0 and below the build's
//! migrates, the file as the last release wrote it is kept beside it as
//! `<file>.pre-v<N>`, N the version this build writes: what the update guard
//! puts back when the release fails (§13.6 (3)). [`super::Store::open`] calls
//! this for `fabric/store.db`; a caller of its own list (Layer 8's node-state
//! store) calls [`copy_before_migration`] between
//! [`super::open_encrypted`] and [`super::schema::migrate_with`].
//!
//! **In order.** What an earlier start left of `<file>.pre-v<N>.tmp` is
//! removed · `wal_checkpoint(TRUNCATE)` folds every commit into the file, and
//! the connection closes · the file is copied to the `.tmp` (0600, the
//! store's owner) and `fsync`ed · the `.tmp` is opened with the key (it must
//! read as the version copied) and, for the fabric store, `settings.clean` is
//! deleted at `FULL`, so a store put back mints a new epoch (§13.6 (3)); it
//! is checkpointed, closed and `fsync`ed · the `.tmp` is renamed to
//! `<file>.pre-v<N>`, the directory `fsync`ed · the store is opened again for
//! its migration.
//!
//! **Cut anywhere** (a kill, a power cut), the store is whole at its old
//! version, its clean record included, and what is left of the copy is a
//! `.tmp` (with the `-wal` and `-shm` SQLite made for it), which the next
//! start removes and never renames in; a name without `.tmp` is always a
//! finished copy. **Failed** (no space, an I/O error, another connection on
//! the store), the `.tmp` is removed, which gives its space back, and the
//! open is refused ([`StoreError::CopyFailed`]): a store never migrates
//! uncopied unless the caller says so ([`MigrationCopy::Skip`]).
//!
//! **One copy per version.** A finished copy already there is of an earlier
//! start of this build whose migration did not end: it is kept, never taken
//! again, as a migration stopped between two of its steps leaves the store at
//! a version the last release cannot read. One that cannot be put back (it
//! does not open with this key, or not as a version this store has passed) is
//! replaced by a new one.
//!
//! The connection is closed while the file is read because POSIX drops a
//! process's locks on a file when it closes *any* descriptor of that file:
//! a read beside the open connection would take SQLite's own away. The
//! caller is the store's one writer (`111d` holds `node/lock`, §13.2); a
//! `-wal` that holds commits when the copy ends, or a store file written or
//! replaced since the copy began, refuses it.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, ErrorCode};

use super::{del, open_encrypted, pragma_int, schema, Result, StoreError, K_CLEAN};
use crate::keys::StoreKey;

/// Whether a migration that is due keeps the store as it was (§13.6 (1)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationCopy {
    /// Copy first; a copy that fails refuses the migration.
    Take,
    /// Migrate with no copy: only for a store under a human's accepted
    /// `update_without_copy` for this release (§13.6 (5)). If the release
    /// then fails, the store stays closed until the next update.
    Skip,
}

const WRITTEN: &str = "another connection writes the store: it cannot be copied";

/// The steps a test cuts the copy at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// The store is folded into one file; no `.tmp` yet.
    Checkpointed,
    /// Half the bytes are in the `.tmp`.
    MidCopy,
    /// Every byte is in the `.tmp` and synced.
    Copied,
    /// The clean record is deleted, the deletion still in the `.tmp`'s WAL.
    CleanErased,
    /// The `.tmp` is finished, its rename next.
    Finished,
    /// Renamed, the directory not synced yet.
    Renamed,
}

/// Layer 8 §13.6 (1): keep the store at `path` as it is, beside it, when
/// `migrations` is about to migrate it: call it on a connection from
/// [`super::open_encrypted`], right before [`schema::migrate_with`] with the
/// same list. Returns the connection to migrate: the one given when no copy
/// is due (a new file, version 0; a file at the list's version, or one
/// `migrate_with` refuses; [`MigrationCopy::Skip`]) or a finished copy is
/// already there, else one opened again after the copy.
///
/// Reads and writes the whole file once: on a blocking thread.
pub fn copy_before_migration(
    conn: Connection,
    path: &Path,
    key: &StoreKey,
    migrations: &[&str],
    copy: MigrationCopy,
) -> Result<Connection> {
    before_migration(conn, path, key, migrations, copy, false)
}

/// [`copy_before_migration`] for `fabric/store.db`, whose copy carries no
/// clean record.
pub(super) fn copy_before_fabric_migration(
    conn: Connection,
    path: &Path,
    key: &StoreKey,
    copy: MigrationCopy,
) -> Result<Connection> {
    before_migration(conn, path, key, schema::MIGRATIONS, copy, true)
}

fn before_migration(
    conn: Connection,
    path: &Path,
    key: &StoreKey,
    migrations: &[&str],
    copy: MigrationCopy,
    erase_clean: bool,
) -> Result<Connection> {
    let found = pragma_int(&conn, "user_version")?;
    let writes = migrations.len() as i64;
    if found <= 0 || found >= writes {
        return Ok(conn);
    }
    let done = beside(path, &format!(".pre-v{writes}"));
    let tmp = beside(&done, ".tmp");
    if copy == MigrationCopy::Skip {
        // Space a cut copy still holds, on a disk too full for one.
        let _ = remove_cut(&tmp);
        return Ok(conn);
    }
    let failed = |e| StoreError::CopyFailed(Box::new(e));
    remove_cut(&tmp).map_err(failed)?;
    if serves(&done, key, found).map_err(failed)? {
        // The start that renamed it may have ended before this.
        sync_dir_of(&done).map_err(failed)?;
        return Ok(conn);
    }
    if let Err(e) = take(conn, path, key, found, erase_clean, &tmp, &done) {
        let _ = remove_cut(&tmp);
        return Err(failed(e));
    }
    open_encrypted(path, key)
}

/// The copy itself, from the open store to the synced rename.
fn take(
    conn: Connection,
    path: &Path,
    key: &StoreKey,
    found: i64,
    erase_clean: bool,
    tmp: &Path,
    done: &Path,
) -> Result<()> {
    // The `-wal` sits beside the file SQLite resolved (a link's target).
    let db = conn
        .path()
        .filter(|p| !p.is_empty())
        .map_or_else(|| path.to_path_buf(), PathBuf::from);
    checkpoint(&conn)?;
    conn.close().map_err(|(_, e)| e)?;
    reach(Step::Checkpointed)?;
    folded(&db)?;
    copy_file(&db, tmp)?;
    // Nobody wrote the store while it was read.
    folded(&db)?;

    let c = open_encrypted(tmp, key)?;
    if pragma_int(&c, "user_version")? != found {
        return Err(StoreError::Corrupt("the migration copy's user_version"));
    }
    if erase_clean {
        c.pragma_update(None, "synchronous", "FULL")?;
        del(&c, K_CLEAN)?;
        reach(Step::CleanErased)?;
    }
    checkpoint(&c)?;
    c.close().map_err(|(_, e)| e)?;
    folded(tmp)?;
    File::open(tmp)?.sync_all()?;
    reach(Step::Finished)?;
    // Those of a file `serves` turned down.
    remove(done, &["-wal", "-shm"])?;
    fs::rename(tmp, done)?;
    reach(Step::Renamed)?;
    sync_dir_of(done)?;
    Ok(())
}

/// `db`'s bytes in a new 0600 `tmp` of the same owner, synced.
fn copy_file(db: &Path, tmp: &Path) -> Result<()> {
    let src = File::open(db)?;
    let from = src.metadata()?;
    // `create_new` follows no link planted at the name.
    let dst = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp)?;
    if dst.metadata()?.uid() != from.uid() {
        // Only root opens another user's 0600 store.
        fchown(&dst, Some(from.uid()), Some(from.gid()))?;
    }
    let mut n = io::copy(&mut (&src).take(from.len() / 2), &mut &dst)?;
    reach(Step::MidCopy)?;
    n += io::copy(&mut &src, &mut &dst)?;
    // A checkpoint that ran meanwhile leaves pages of two states here, and
    // maybe no `-wal` that shows it.
    if written(&fs::metadata(db)?) != written(&from) {
        return Err(StoreError::Invalid(WRITTEN));
    }
    if n != from.len() || dst.metadata()?.len() != n {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    dst.sync_all()?;
    reach(Step::Copied)
}

/// What moves when a file is written, or another takes its name. Not the
/// ctime, which a backup's hard link or `chmod` moves with no byte written.
fn written(m: &Metadata) -> (u64, u64, u64, i64, i64) {
    (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec())
}

/// `PRAGMA wal_checkpoint(TRUNCATE)`, to its end: it answers a row, not an
/// error, when another connection on the file kept it from finishing.
fn checkpoint(conn: &Connection) -> Result<()> {
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    if busy != 0 {
        return Err(StoreError::Invalid(
            "another connection holds the store: it cannot be copied",
        ));
    }
    Ok(())
}

/// Refuse a closed store file whose `-wal` holds commits: its bytes alone are
/// not the store.
fn folded(db: &Path) -> Result<()> {
    match fs::symlink_metadata(beside(db, "-wal")) {
        Ok(m) if m.len() > 0 => Err(StoreError::Invalid(WRITTEN)),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Whether `done` is a finished copy that can still be put back for a store
/// now at version `found`. An answer that says nothing about the file (an I/O
/// error, no memory) is an error, never a reason to replace it.
fn serves(done: &Path, key: &StoreKey, found: i64) -> Result<bool> {
    match fs::symlink_metadata(done) {
        Ok(m) if m.is_file() => {}
        Ok(_) => {
            return Err(StoreError::Invalid(
                "the migration copy's name is held by something that is not a file",
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    // A finished copy is one file, and the guard puts that one back: a `-wal`
    // beside it is not of it, and SQLite would write it in.
    remove(done, &["-wal", "-shm"])?;
    let c = match open_encrypted(done, key) {
        Ok(c) => c,
        Err(StoreError::WrongKey) => return Ok(false),
        Err(StoreError::Sql(rusqlite::Error::SqliteFailure(e, _)))
            if e.code == ErrorCode::DatabaseCorrupt =>
        {
            return Ok(false)
        }
        Err(e) => return Err(e),
    };
    let version = pragma_int(&c, "user_version")?;
    c.close().map_err(|(_, e)| e)?;
    Ok(version > 0 && version <= found)
}

/// Remove a cut copy. Its `-wal` and `-shm` go too: SQLite would replay a
/// `-wal` left by one copy into the next one made under the same name.
fn remove_cut(tmp: &Path) -> Result<()> {
    remove(tmp, &["-wal", "-shm", ""])
}

/// Remove `<file><suffix>` for each suffix; one that is not there is done.
fn remove(file: &Path, suffixes: &[&str]) -> Result<()> {
    for suffix in suffixes {
        match fs::remove_file(beside(file, suffix)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// `fsync` the directory that holds `file`, which makes a rename in it last.
fn sync_dir_of(file: &Path) -> Result<()> {
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty());
    File::open(dir.unwrap_or(Path::new(".")))?.sync_all()?;
    Ok(())
}

/// `<file><suffix>`.
fn beside(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(not(test))]
fn reach(_: Step) -> Result<()> {
    Ok(())
}

#[cfg(test)]
fn reach(step: Step) -> Result<()> {
    fault::hit(step)
}

/// The test fault point: what this thread's next copy meets at one [`Step`].
#[cfg(test)]
pub(super) mod fault {
    use std::cell::Cell;

    use super::{Result, Step};

    /// How the copy is cut.
    #[derive(Debug, Clone, Copy)]
    pub enum Cut {
        /// The step fails with this `errno`.
        Errno(i32),
        /// The process ends there, with this exit status: no destructor runs
        /// and no connection closes, as at a kill.
        Kill(i32),
        /// This runs there and the copy goes on: another writer's turn.
        Meanwhile(fn()),
    }

    thread_local! {
        static ARMED: Cell<Option<(Step, Cut)>> = const { Cell::new(None) };
    }

    pub fn arm(step: Step, cut: Cut) {
        ARMED.set(Some((step, cut)));
    }

    /// Whether the armed cut has not been reached.
    pub fn disarm() -> bool {
        ARMED.take().is_some()
    }

    pub(super) fn hit(step: Step) -> Result<()> {
        match ARMED.get() {
            Some((at, cut)) if at == step => {
                ARMED.set(None);
                match cut {
                    Cut::Errno(e) => Err(std::io::Error::from_raw_os_error(e).into()),
                    Cut::Kill(status) => std::process::exit(status),
                    Cut::Meanwhile(f) => {
                        f();
                        Ok(())
                    }
                }
            }
            _ => Ok(()),
        }
    }
}
