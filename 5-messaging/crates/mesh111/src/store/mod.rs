//! §10 — the encrypted local store (`fabric/store.db`, SQLCipher via
//! `rusqlite`), plus the §4 persistence of transmit/receive sequence state.
//!
//! - **Engine (§10.1):** raw 32-byte key (`PRAGMA key = "x'…'"`, no PBKDF2 at
//!   open), `cipher_compatibility = 4` (file format pinned to SQLCipher 4),
//!   WAL, `temp_store = MEMORY`, `auto_vacuum = INCREMENTAL`,
//!   `secure_delete = ON`, `journal_size_limit` = 4 MiB (Layer 8 §13.5:
//!   the WAL is cut back after a checkpoint instead of keeping its
//!   high-water size), `synchronous = FULL` on sequence-allocating (and
//!   other promise-bearing) transactions, NORMAL otherwise. One DB, 0600.
//! - **The engine as a seam (Layer 8 §2.7 S2):** [`open_encrypted`] is this
//!   open's first half (the 0700 directory, the 0600 file, the key and the
//!   pragmas) for any SQLCipher file: Layer 8's node-state store
//!   (`node/state.db`), its export verb and its migration copy. It takes no
//!   epoch decision and never reads or erases the clean record;
//!   [`schema::migrate_with`] runs a caller's own migration list.
//! - **The migration copy (Layer 8 §13.6 (1), amending §10.3):** before an
//!   older store migrates, the file as it was is kept as
//!   `store.db.pre-v<N>` ([`copy_before_migration`], [`MigrationCopy`]): what
//!   the update guard puts back when a release fails. A copy that fails
//!   refuses the open and leaves the store as it was.
//! - **Clean-shutdown record (§10.1):** `settings.clean = 1` **and** the L2
//!   `announce_last`, written by [`Store::close`]; [`Store::open`] reads both,
//!   then erases `clean` durably so a crash in this run is seen next time.
//! - **Epochs (§4):** [`Store::open`] decides whether a new epoch must be
//!   minted ([`EpochDecision`]); the caller mints through the identity handle
//!   (`Sealer::next_announce_counter`) and hands the value back with
//!   [`Store::record_epoch`]. Until then — or while the identity holder
//!   reports `RestoreFloorRequired` ([`Store::set_restore_pending`]) — no
//!   sequence number is allocated, so nothing can be sealed.
//! - **Schema (§10.3)** with migrations via `PRAGMA user_version`
//!   ([`schema`]); tx/rx state ([`tx`], [`rx`]); rows ([`rows`]); blob
//!   refcounts ([`blobs`]); capacity-only pruning ([`prune`], §10.4).
//! - **Foreign messages (Layer 6 §3, schema v3)** ([`foreign`]): the bridge's
//!   conversations, messages, relay edges, loop-guard keys and send groups.
//!   They draw `local_seq` from the same counter ([`next_local_seq`]): one
//!   store-wide sequence, never a second one.
//! - **Forward rows (Layer 7 §5, schema v4)** ([`rows::Fwd`]): `custody`
//!   rows a hub holds for another hub, `fwd != 0` with their origin in
//!   `fwd_from`, in their own class ([`Class::Transit`]) with a default
//!   quota and a per-origin share ([`prune`], Layer 7 §5.8). With no pairing
//!   nothing writes one: every row stays `fwd = 0`, `fwd_from` NULL.
//! - **Custody totals and indexes (schema v5)** ([`schema`],
//!   [`prune::custody_total`]): triggers on `custody` keep the row count
//!   and byte sums of the member rows, the forward rows, the protected
//!   forward rows and each origin's protected forward rows; four partial
//!   indexes hold a dest's uncommitted rows, the protected forward rows,
//!   the committed rows and a dest's protected forward rows;
//!   [`schema::heal`] re-creates a missing one at open. What that makes
//!   of the per-item paths on a hub (the Pi floor): **constant in the
//!   `custody` rows held** — a put's dedup, origin share, class quota and
//!   insert (its triggers and one partial-index entry for a member row,
//!   three for a forward row), the custody and forward gauges
//!   ([`Store::custody_stats`], [`Store::forward_stats`]), a forward
//!   commit, a prune delete, a pass at rest's custody inputs; **bounded by
//!   what is read** — a member's `MAILBOX_COMMIT` and `ENROLL_OK` floor
//!   (that member's uncommitted rows), a forwarder page (the rows it
//!   returns), the forwarder's probe-restart read (at most the resident
//!   window's worth of a dest's protected forward rows,
//!   `Store::forward_waits_for_dest`), a pass that prunes (the committed
//!   rows of the classes it prunes, [`prune`]); **still growing with the
//!   store** — live bytes, a sum over the present blobs, on every
//!   admission and every pass, and the total of a bulk class or Foreign
//!   that has a quota set ([`prune`]).
//!
//! No wall clock anywhere: ages are the store's local insertion sequence.

use std::fs::{self, DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};

use crate::blobs::{BlobDir, BlobError};
use crate::keys::{KeyError, KeyProvider, StoreKey};

pub mod blobs;
mod copy;
pub mod foreign;
pub mod prune;
pub mod rows;
pub mod rx;
pub mod schema;
pub mod tx;

#[cfg(test)]
mod tests;

pub use blobs::BlobRow;
pub use copy::{copy_before_migration, MigrationCopy};
pub use foreign::{
    EdgeConsent, EdgeCounter, EdgeNew, EdgeOversize, EdgeRow, ForeignAuth, ForeignConversationRow,
    ForeignDir, ForeignInsert, ForeignKind, ForeignMessageRow, ForeignSend, ForeignState,
    GroupPart, MetaValue, SendGroupRow, StateChange, FOREIGN_SEEN_CAP, MAX_FOREIGN_BATCH,
    MAX_FOREIGN_BODY,
};
pub use prune::{DiskSpace, PruneReport, PruneStep, PrunedItem, PrunedRef, Watermarks};
pub use rows::{
    is_chat_row, Class, ContactRow, CustodyItem, CustodyPut, Dir, ForwardHead, ForwardItem, Fwd,
    MessageRow, MsgState, NewMessage, OutboxFrag, RequestPut, RequestRefusal, ThreadCounts, Trust,
    FWD_FROM_LEN,
};
pub use rx::{FragOffer, Offer, Partial, PartialRef, RxEpoch};
pub use tx::Seq;

/// The DB file name inside the fabric directory (§2: `fabric/store.db`).
pub const DB_FILE: &str = "store.db";
/// The blob directory inside the fabric directory (§2: `fabric/blobs/`).
pub const BLOB_DIR: &str = "blobs";
/// The largest `n` within one epoch: `n` would wrap 2^32 beyond it (§4).
pub const N_MAX: u64 = u32::MAX as u64;
/// `PRAGMA journal_size_limit` on every store this module opens (Layer 8
/// §13.5, amending §10.1): 4 MiB, about the WAL of SQLite's 1,000-page
/// automatic checkpoint at 4 KiB pages (Layer 8 research R04, fork 4). The
/// first commit after a completed checkpoint restarts the WAL and cuts the
/// file back to this size, so it does not keep its high-water size. The
/// lead's number, a default measured at build. `wal_autocheckpoint`,
/// `cache_size` and `mmap_size` stay unset (SQLite's defaults).
pub(crate) const JOURNAL_SIZE_LIMIT: i64 = 4 * 1024 * 1024;

/// Typed store failures (never a panic on input).
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("blob: {0}")]
    Blob(#[from] BlobError),
    #[error("key: {0}")]
    Key(#[from] KeyError),
    #[error("wrong store key, or not a store")]
    WrongKey,
    #[error("SQLCipher is not linked (refusing a plaintext store)")]
    NoCipher,
    #[error("pragma {0} did not take effect")]
    Pragma(&'static str),
    #[error("schema version {found} is newer than this build ({supported})")]
    SchemaTooNew { found: i64, supported: i64 },
    /// Layer 8 §13.6 (1): the store is as it was, at its old version.
    #[error("no copy could be kept before the migration, so the store was not migrated: {0}")]
    CopyFailed(#[source] Box<StoreError>),
    #[error("restore pending: nothing is sealed until the restore floor is set")]
    RestorePending,
    #[error("no epoch minted for this run yet")]
    EpochNotMinted,
    #[error("epoch exhausted: n would wrap 2^32; mint a new epoch")]
    EpochExhausted,
    #[error("epoch {new} does not exceed the recorded epoch {recorded}")]
    EpochNotIncreasing { new: u64, recorded: u64 },
    #[error("value out of range: {0}")]
    OutOfRange(&'static str),
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    #[error("corrupt store row: {0}")]
    Corrupt(&'static str),
    #[error("key material differs from the pinned contact")]
    KeyConflict,
    #[error("store full: new custody and new bulk are refused")]
    StoreFull,
    #[error("not found")]
    NotFound,
    #[error("object key not held (a ciphertext-only blob)")]
    NoObjectKey,
}

impl StoreError {
    /// The store could not write now and may later (a full disk, a lock, an
    /// I/O error), whatever was given to it.
    pub(crate) fn may_pass(&self) -> bool {
        use rusqlite::ErrorCode as E;
        match self {
            StoreError::Io(_) => true,
            StoreError::Sql(e) => matches!(
                e.sqlite_error_code(),
                Some(
                    E::DiskFull
                        | E::SystemIoFailure
                        | E::DatabaseBusy
                        | E::DatabaseLocked
                        | E::ReadOnly
                        | E::CannotOpen
                        | E::PermissionDenied
                        | E::OutOfMemory
                )
            ),
            _ => false,
        }
    }
}

/// Result alias.
pub type Result<T, E = StoreError> = std::result::Result<T, E>;

/// What the caller learned about this run at open (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenParams {
    /// The live identity's L2 `announce_last` (`Sealer::announce_last`).
    pub announce_last: u64,
    /// A restore floor was set since the last run (L2 §8.4).
    pub restore_floor_set: bool,
}

/// Why a new epoch must be minted at this open (§4: any one suffices).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MintReasons {
    /// The clean-shutdown record is absent (crash, first open, or a mint
    /// still pending from an earlier run).
    pub unclean: bool,
    /// The recorded `announce_last` differs from the live identity's
    /// (e.g. `store.db` restored from a backup onto a live identity).
    pub announce_mismatch: bool,
    /// A restore floor was set since the last run.
    pub restore_floor: bool,
    /// A stream's `n` in the recorded epoch would wrap 2^32.
    pub n_exhausted: bool,
}

impl MintReasons {
    /// Whether any condition holds.
    pub fn any(&self) -> bool {
        self.unclean || self.announce_mismatch || self.restore_floor || self.n_exhausted
    }
}

/// [`Store::open`]'s §4 verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpochDecision {
    /// Keep the recorded epoch; sequence allocation may proceed.
    Keep { epoch: u64 },
    /// Mint a fresh epoch (`Sealer::next_announce_counter`, committed) and
    /// pass it to [`Store::record_epoch`] before anything is sealed.
    Mint(MintReasons),
}

/// The store's epoch state for this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpochState {
    /// Sequence numbers are allocated under `epoch`.
    Ready { epoch: u64 },
    /// A mint is owed; allocation refused ([`StoreError::EpochNotMinted`]).
    MintRequired(MintReasons),
    /// The identity holder reports `RestoreFloorRequired`; allocation
    /// refused ([`StoreError::RestorePending`]), outbox stays `queued`.
    RestorePending,
}

/// Commit durability of one transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Durability {
    /// `synchronous = NORMAL` (WAL): routine bookkeeping.
    Normal,
    /// `synchronous = FULL`: sequence allocation, epochs, the clean record,
    /// and anything a receipt promises (§4, §10.1).
    Full,
}

/// The open store: one SQLCipher connection plus the blob directory.
pub struct Store {
    pub(crate) conn: Connection,
    pub(crate) dir: PathBuf,
    pub(crate) blobs: BlobDir,
    epoch: EpochState,
    pub(crate) store_full: bool,
    pub(crate) full_classes: Vec<Class>,
    pub(crate) last_disk: Option<DiskSpace>,
    /// Missing schema v5 indexes the open could not re-create
    /// ([`schema::heal`]: never fatal; the fabric counts them as errors at
    /// start, and the next open tries again).
    pub(crate) heal_failed: u32,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("dir", &self.dir)
            .field("epoch", &self.epoch)
            .field("store_full", &self.store_full)
            .finish_non_exhaustive()
    }
}

// Settings keys (§10.1 clean record, §4 epoch, §10.4 capacity).
pub(crate) const K_CLEAN: &str = "clean";
pub(crate) const K_ANNOUNCE_LAST: &str = "announce_last";
pub(crate) const K_EPOCH: &str = "epoch";
pub(crate) const K_LOCAL_SEQ: &str = "local_seq";

impl Store {
    /// Open (or create) the store in the fabric directory `dir` with a key
    /// from `provider` (§10.2). See [`Store::open`].
    pub fn open_with(
        dir: &Path,
        provider: &dyn KeyProvider,
        params: &OpenParams,
    ) -> Result<(Store, EpochDecision)> {
        Store::open_with_copy(dir, provider, params, MigrationCopy::Take)
    }

    /// [`Store::open_with`], the caller saying whether a due migration keeps
    /// a copy first (Layer 8 §13.6 (1)): [`MigrationCopy::Skip`] only for a
    /// store under an accepted `update_without_copy` (§13.6 (5)).
    pub fn open_with_copy(
        dir: &Path,
        provider: &dyn KeyProvider,
        params: &OpenParams,
        copy: MigrationCopy,
    ) -> Result<(Store, EpochDecision)> {
        let key = provider.store_key()?;
        Store::open_copying(dir, &key, params, copy)
    }

    /// Open (or create) `dir/store.db` and `dir/blobs/`, apply the §10.1
    /// pragmas, migrate the schema (an older store is first kept as
    /// `store.db.pre-v<N>`, or the open is refused as
    /// [`StoreError::CopyFailed`], Layer 8 §13.6 (1); then re-create any
    /// missing schema v5 trigger, index or fixed totals key,
    /// [`schema::heal`]; an index it cannot re-create is counted in
    /// `heal_failed`, never fatal), and decide the §4 epoch for this run.
    ///
    /// The clean-shutdown record is consumed: after this returns, a crash
    /// leaves it absent, so the next open mints.
    pub fn open(dir: &Path, key: &StoreKey, params: &OpenParams) -> Result<(Store, EpochDecision)> {
        Store::open_copying(dir, key, params, MigrationCopy::Take)
    }

    fn open_copying(
        dir: &Path,
        key: &StoreKey,
        params: &OpenParams,
        copy: MigrationCopy,
    ) -> Result<(Store, EpochDecision)> {
        // `dir` 0700 when absent, `store.db` 0600, the key and the §10.1
        // pragmas: the Layer 8 §2.7 S2 seam is this open's first half.
        let db = dir.join(DB_FILE);
        let conn = open_encrypted(&db, key)?;
        let conn = copy::copy_before_fabric_migration(conn, &db, key, copy)?;
        schema::migrate(&conn)?;
        let heal_failed = schema::heal(&conn)?;

        let blobs = BlobDir::open(dir.join(BLOB_DIR))?;
        let mut store = Store {
            conn,
            dir: dir.to_path_buf(),
            blobs,
            epoch: EpochState::MintRequired(MintReasons::default()),
            store_full: false,
            full_classes: Vec::new(),
            last_disk: None,
            heal_failed,
        };
        let decision = store.decide_epoch(params)?;
        store.epoch = match decision {
            EpochDecision::Keep { epoch } => EpochState::Ready { epoch },
            EpochDecision::Mint(r) => EpochState::MintRequired(r),
        };
        store.load_capacity()?;
        store.sweep_blob_orphans()?;
        Ok((store, decision))
    }

    /// §4: the four mint conditions, then consume the clean record.
    fn decide_epoch(&mut self, params: &OpenParams) -> Result<EpochDecision> {
        let decision = self.with_tx(Durability::Full, |tx| {
            let clean = get_i64(tx, K_CLEAN)? == Some(1);
            let recorded_al = get_u64(tx, K_ANNOUNCE_LAST)?;
            let epoch = get_u64(tx, K_EPOCH)?;
            let mut r = MintReasons {
                unclean: !clean || epoch.is_none(),
                announce_mismatch: recorded_al != Some(params.announce_last),
                restore_floor: params.restore_floor_set,
                n_exhausted: false,
            };
            if let Some(e) = epoch {
                r.n_exhausted = tx::epoch_exhausted(tx, e)?;
            }
            // Erase the clean record (absent ⇒ unclean next time).
            del(tx, K_CLEAN)?;
            Ok(match (r.any(), epoch) {
                (false, Some(epoch)) => EpochDecision::Keep { epoch },
                _ => EpochDecision::Mint(r),
            })
        })?;
        Ok(decision)
    }

    /// The epoch state of this run.
    pub fn epoch_state(&self) -> EpochState {
        self.epoch
    }

    /// Record a freshly minted epoch (a committed L2 announce-counter value,
    /// §4). Must exceed every epoch recorded before; committed with
    /// `synchronous = FULL`. Clears `MintRequired`/`RestorePending`; also
    /// used mid-run after [`StoreError::EpochExhausted`].
    pub fn record_epoch(&mut self, epoch: u64) -> Result<()> {
        to_i64(epoch, "epoch")?;
        self.with_tx(Durability::Full, |tx| {
            if let Some(recorded) = get_u64(tx, K_EPOCH)? {
                if epoch <= recorded {
                    return Err(StoreError::EpochNotIncreasing {
                        new: epoch,
                        recorded,
                    });
                }
            }
            set_u64(tx, K_EPOCH, epoch)
        })?;
        self.epoch = EpochState::Ready { epoch };
        Ok(())
    }

    /// The identity holder reports `RestoreFloorRequired` (§4): refuse
    /// sequence allocation until a new epoch is recorded.
    pub fn set_restore_pending(&mut self) {
        self.epoch = EpochState::RestorePending;
    }

    /// The current epoch, or the reason allocation is refused.
    pub(crate) fn ready_epoch(&self) -> Result<u64> {
        match self.epoch {
            EpochState::Ready { epoch } => Ok(epoch),
            EpochState::MintRequired(_) => Err(StoreError::EpochNotMinted),
            EpochState::RestorePending => Err(StoreError::RestorePending),
        }
    }

    /// §10.1 clean close: write `clean = 1` and the live `announce_last`
    /// (FULL), checkpoint the WAL, close. When no epoch was recorded this run
    /// (a mint is still owed), the record is **not** written, so the next
    /// open mints (fail closed). Dropping a `Store` without `close` is an
    /// unclean shutdown.
    pub fn close(mut self, announce_last: u64) -> Result<()> {
        to_i64(announce_last, "announce_last")?;
        if matches!(self.epoch, EpochState::Ready { .. }) {
            self.with_tx(Durability::Full, |tx| {
                set_u64(tx, K_ANNOUNCE_LAST, announce_last)?;
                set_i64(tx, K_CLEAN, 1)
            })?;
        }
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        self.conn.close().map_err(|(_, e)| StoreError::Sql(e))
    }

    /// The fabric directory this store lives in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The blob directory (`fabric/blobs/`).
    pub fn blob_dir(&self) -> &BlobDir {
        &self.blobs
    }

    /// Run `f` in one IMMEDIATE transaction at the given durability.
    pub(crate) fn with_tx<T>(
        &mut self,
        sync: Durability,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        if sync == Durability::Full {
            self.conn.pragma_update(None, "synchronous", "FULL")?;
        }
        let res = (|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let v = f(&tx)?;
            tx.commit()?;
            Ok(v)
        })();
        if sync == Durability::Full {
            let reset = self.conn.pragma_update(None, "synchronous", "NORMAL");
            if res.is_ok() {
                reset?;
            }
        }
        res
    }

    /// The current `synchronous` level (0 OFF, 1 NORMAL, 2 FULL, 3 EXTRA).
    pub fn synchronous_level(&self) -> Result<i64> {
        pragma_int(&self.conn, "synchronous")
    }
}

/// Layer 8 §2.7 S2 (§2.2 rules 1 and 3): open (or create) the SQLCipher file
/// at `path` with `key` exactly as [`Store::open`] opens `store.db`, and
/// nothing more.
///
/// - **Modes:** `path`'s directory is created 0700 when absent (an existing
///   one is left as it is). A new file is created 0600 before SQLite touches
///   it, so SQLite gives its `-wal` and `-shm` 0600 too. An existing path
///   must be a regular file, or a link to one (followed, as SQLite follows
///   it): a directory, a device, a FIFO or a socket is refused
///   ([`StoreError::Invalid`]) before SQLite opens it. An existing file, its
///   `-wal` and its `-shm` (SQLite makes them with the file's mode) are set
///   to 0600 only once the key has opened the file, and each only when its
///   mode is another: a refused open leaves the file's mode and ctime as
///   they were, and an open of a file already 0600 makes no chmod (one
///   would move its ctime).
/// - **Engine (§10.1):** the raw key and `cipher_compatibility = 4`; a
///   library that is not SQLCipher is refused ([`StoreError::NoCipher`]);
///   the first read decrypts page 1, so a wrong key or a plaintext SQLite
///   file fails there ([`StoreError::WrongKey`]) and the refused connection
///   closes without a checkpoint: the file and a `-wal` a crash left are
///   not written (the WAL stays, Layer 8 §13.7's unclean signal; SQLite may
///   leave its `-shm` index beside it). Then `auto_vacuum = INCREMENTAL`
///   (set only on a file that does not read it already: a new file takes
///   it; a FULL file is converted by its first open, one commit; a file
///   with tables and no auto-vacuum cannot take it and is not written),
///   WAL, `temp_store = MEMORY`, `secure_delete = ON`, `foreign_keys = ON`,
///   `synchronous = NORMAL` and `journal_size_limit` = 4 MiB (Layer 8
///   §13.5). The WAL mode, `temp_store`, `secure_delete`, `foreign_keys`,
///   `journal_size_limit` and the SQLCipher 4 format are read back; the
///   auto-vacuum mode is [`schema::migrate_with`]'s check, which refuses a
///   file without it.
///
/// No schema (a caller runs its own list through [`schema::migrate_with`]),
/// no epoch decision, and the clean record (`settings.clean` of a fabric
/// store) is neither read nor erased: Layer 8's export (§13.2) and migration
/// copy (§13.6) open `store.db` through it for that reason. On an existing
/// file the open commits nothing (Layer 8 §2.2 rule 9); a new, empty file
/// gets its header page (page 1) and no table. The connection is left at
/// `synchronous = NORMAL`: a caller raises it to FULL around its own
/// promise-bearing transactions, as [`Store`] does.
///
/// ```no_run
/// use mesh111::keys::{KeyProvider, NODE_STATE_KDF_TAG};
/// use mesh111::store::{open_encrypted, schema::migrate_with, StoreError};
///
/// const OWN: &[&str] = &["CREATE TABLE meta (key TEXT PRIMARY KEY, value ANY) STRICT;"];
///
/// fn open_node_state(root: &std::path::Path, keys: &dyn KeyProvider) -> Result<(), StoreError> {
///     let key = keys.key_for(NODE_STATE_KDF_TAG)?;
///     let conn = open_encrypted(&root.join("node").join("state.db"), &key)?;
///     migrate_with(&conn, OWN)?;
///     Ok(())
/// }
/// ```
pub fn open_encrypted(path: &Path, key: &StoreKey) -> Result<Connection> {
    // A bare file name lives in the current directory: nothing to create.
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        if !dir.exists() {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
    }
    // A new file: 0600 before SQLite touches it; SQLite gives -wal/-shm the
    // same mode. An existing one: a regular file (a link is followed, as
    // SQLite follows it), or refused before SQLite opens it.
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if !fs::metadata(path)?.is_file() {
                return Err(StoreError::Invalid("store path is not a regular file"));
            }
        }
        Err(e) => return Err(e.into()),
    }
    engine_ready();
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    apply_key_and_pragmas(&conn, key)?;
    // The key has opened it: now the file, and the -wal and -shm SQLite made
    // with its mode, are set to 0600 where they are not. They sit beside the
    // path SQLite resolved (a link's target).
    let db = conn
        .path()
        .filter(|p| !p.is_empty())
        .map_or_else(|| path.to_path_buf(), PathBuf::from);
    for suffix in ["", "-wal", "-shm"] {
        let mut name = db.clone().into_os_string();
        name.push(suffix);
        set_0600(Path::new(&name))?;
    }
    Ok(conn)
}

/// Start the engine whole, once in a process, before its first use. SQLite
/// calls itself initialized, and lets other threads in, before SQLCipher's
/// own start has run (`sqlite3_initialize`, `SQLITE_EXTRA_INIT`): a store that
/// a second thread opened in between was refused as if it had no key. Every
/// first use of a process goes through here, an in-memory one too.
pub fn engine_ready() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    // An engine that cannot start says so to the open that follows.
    STARTED.call_once(|| drop(Connection::open_in_memory()));
}

/// Layer 8 §2.2 rule 1: set `p` to 0600 when it is a regular file with
/// another mode. Nothing when it is absent, not a regular file, or 0600
/// already: a chmod to the same mode would still move its ctime.
fn set_0600(p: &Path) -> Result<()> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_file() && m.permissions().mode() & 0o7777 != 0o600 => {
            fs::set_permissions(p, fs::Permissions::from_mode(0o600))?;
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// §10.1 — key first, then the format pin, then verify the key opens the
/// file, then the operational pragmas.
fn apply_key_and_pragmas(conn: &Connection, key: &StoreKey) -> Result<()> {
    {
        let lit = key.sqlcipher_literal();
        let mut sql = zeroize::Zeroizing::new(String::with_capacity(80));
        sql.push_str("PRAGMA key = \"");
        sql.push_str(&lit);
        sql.push_str("\";");
        conn.execute_batch(&sql)?;
    }
    conn.execute_batch("PRAGMA cipher_compatibility = 4;")?;
    // A plaintext SQLite would silently ignore `PRAGMA key`: refuse it.
    let version: Option<String> = conn
        .query_row("PRAGMA cipher_version", [], |r| r.get(0))
        .optional()?;
    if version.as_deref().is_none_or(str::is_empty) {
        return Err(StoreError::NoCipher);
    }
    // Until the key is proven, closing must not checkpoint: a WAL a crash
    // left is opened (and indexed) before page 1 is read, and the refused
    // connection's close would copy it into the file and delete it, the
    // node-state store's unclean signal (Layer 8 §13.7). Back to SQLite's
    // default once page 1 has decrypted.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    // The first read decrypts page 1: a wrong key fails here.
    match conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    }) {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::NotADatabase =>
        {
            return Err(StoreError::WrongKey)
        }
        Err(e) => return Err(e.into()),
    }
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
    // INCREMENTAL takes on a file with no tables yet (a new one) and converts
    // a FULL one (one commit, at its first open); a file with tables and no
    // auto-vacuum cannot take it without a VACUUM, and SQLite then writes
    // nothing. Every store this code creates has it from its first page, and
    // `schema::migrate_with` refuses a file without it. Set only when the
    // file does not read INCREMENTAL already: on one that does, setting it
    // again rewrites header page 1 (its incremental-vacuum field, unchanged)
    // in a write transaction, a commit on every open, which an open that only
    // reads must not make (Layer 8 §2.2 rule 9, §2.7 S2). The resulting file
    // is the same either way.
    if pragma_int(conn, "auto_vacuum")? != 2 {
        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;
    }
    let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::Pragma("journal_mode"));
    }
    conn.execute_batch(
        "PRAGMA temp_store = MEMORY;
         PRAGMA secure_delete = ON;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;",
    )?;
    // Layer 8 §13.5: per connection, never stored in the file; it writes nothing.
    conn.pragma_update(None, "journal_size_limit", JOURNAL_SIZE_LIMIT)?;
    check_pragma(conn, "temp_store", 2)?;
    check_pragma(conn, "secure_delete", 1)?;
    check_pragma(conn, "foreign_keys", 1)?;
    check_pragma(conn, "journal_size_limit", JOURNAL_SIZE_LIMIT)?;
    // `cipher_compatibility` is write-only; verify the SQLCipher 4 format
    // parameters it pins instead (4 KiB pages, HMAC-SHA512, PBKDF2-SHA512).
    for (pragma, want) in [
        ("cipher_page_size", "4096"),
        ("cipher_hmac_algorithm", "HMAC_SHA512"),
        ("cipher_kdf_algorithm", "PBKDF2_HMAC_SHA512"),
    ] {
        let got: Option<String> = conn
            .query_row(&format!("PRAGMA {pragma}"), [], |r| r.get(0))
            .optional()?;
        if got.as_deref() != Some(want) {
            return Err(StoreError::Pragma("cipher_compatibility"));
        }
    }
    Ok(())
}

/// An integer pragma. SQLCipher answers some (e.g. `page_size`, routed to
/// `cipher_page_size`) as text, so both forms are accepted.
pub(crate) fn pragma_int(conn: &Connection, name: &'static str) -> Result<i64> {
    let v: rusqlite::types::Value = conn.pragma_query_value(None, name, |r| r.get(0))?;
    match v {
        rusqlite::types::Value::Integer(i) => Ok(i),
        rusqlite::types::Value::Text(t) => t.trim().parse().map_err(|_| StoreError::Pragma(name)),
        _ => Err(StoreError::Pragma(name)),
    }
}

/// `PRAGMA incremental_vacuum` stepped to its end (Layer 8 §13.4 (3); the
/// store is `auto_vacuum = INCREMENTAL`). The statement frees one freelist
/// page per step and answers one row for each, so a single step (rusqlite's
/// `execute_batch`, which steps a statement once) frees one page only.
/// Nothing runs when the freelist is empty. Returns the pages freed.
pub(crate) fn vacuum_freelist(conn: &Connection) -> Result<u64> {
    if pragma_int(conn, "freelist_count")? <= 0 {
        return Ok(0);
    }
    let mut st = conn.prepare("PRAGMA incremental_vacuum")?;
    let mut rows = st.query([])?;
    let mut freed = 0u64;
    while rows.next()?.is_some() {
        freed = freed.saturating_add(1);
    }
    Ok(freed)
}

fn check_pragma(conn: &Connection, name: &'static str, want: i64) -> Result<()> {
    let got = pragma_int(conn, name)?;
    if got == want {
        Ok(())
    } else {
        Err(StoreError::Pragma(name))
    }
}

// ---------------------------------------------------------------------------
// Settings + integer helpers (shared by the submodules)
// ---------------------------------------------------------------------------

/// u64 → SQLite INTEGER, refusing values above `i64::MAX` (fail closed).
pub(crate) fn to_i64(v: u64, what: &'static str) -> Result<i64> {
    i64::try_from(v).map_err(|_| StoreError::OutOfRange(what))
}

/// SQLite INTEGER → u64, refusing negatives (a corrupt row).
pub(crate) fn to_u64(v: i64, what: &'static str) -> Result<u64> {
    u64::try_from(v).map_err(|_| StoreError::Corrupt(what))
}

pub(crate) fn get_i64(c: &Connection, key: &str) -> Result<Option<i64>> {
    Ok(
        c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get::<_, i64>(0)
        })
        .optional()?,
    )
}

pub(crate) fn set_i64(c: &Connection, key: &str, v: i64) -> Result<()> {
    c.execute(
        "INSERT INTO settings(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![key, v],
    )?;
    Ok(())
}

pub(crate) fn get_u64(c: &Connection, key: &str) -> Result<Option<u64>> {
    match get_i64(c, key)? {
        Some(v) => Ok(Some(to_u64(v, "settings value")?)),
        None => Ok(None),
    }
}

pub(crate) fn set_u64(c: &Connection, key: &str, v: u64) -> Result<()> {
    set_i64(c, key, to_i64(v, "settings value")?)
}

pub(crate) fn del(c: &Connection, key: &str) -> Result<()> {
    c.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    Ok(())
}

/// The next local insertion sequence — the store's only notion of age
/// (§10.4: never a clock). Must run inside the caller's transaction. The
/// **one** store-wide counter: 111 rows and every Layer 6 foreign row
/// (`foreign_messages`, `send_groups`, §3 "Order and time") draw from it.
pub(crate) fn next_local_seq(c: &Connection) -> Result<u64> {
    let next = get_u64(c, K_LOCAL_SEQ)?.unwrap_or(0) + 1;
    set_u64(c, K_LOCAL_SEQ, next)?;
    Ok(next)
}

/// The current (last issued) local sequence.
pub(crate) fn current_local_seq(c: &Connection) -> Result<u64> {
    Ok(get_u64(c, K_LOCAL_SEQ)?.unwrap_or(0))
}

/// A 32-byte id column → array (length checked before use).
pub(crate) fn id32(v: Vec<u8>, what: &'static str) -> Result<[u8; 32]> {
    <[u8; 32]>::try_from(v.as_slice()).map_err(|_| StoreError::Corrupt(what))
}
