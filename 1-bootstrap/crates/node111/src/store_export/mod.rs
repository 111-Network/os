//! Layer 8 row L3 (§13.2; §13.1 the tar; §2.7 S2, S3; §3 J6; §22 D6): `111 store export` and
//! `111 store import`, the node's encrypted stores as one file and back.
//!
//! Both run as the node user, never over HTTP, with the daemon stopped: they take `node/lock`
//! without waiting and hold it to the end.
//!
//! **Export** folds each store's WAL into its file (after a crash the last commits sit there), then
//! tars [`MANIFEST`], the stores and what belongs to the fabric store (`display-times*` and the blob
//! files that cannot be fetched again) into [`format`]'s sealed file. The stores stay SQLCipher
//! inside it. A store that does not open is refused, never skipped.
//!
//! **Import** never leaves the node without a whole store, whatever ends it:
//!
//! 1. The signature, then every entry, is checked and written to [`STAGING`] beside its place;
//!    `quick_check` runs there, and there the fabric store loses its clean record, so its first open
//!    mints a new epoch.
//! 2. The stores in place are folded, every file about to be replaced gets a second name in
//!    [`STAGING`], and the blob files are placed. Until here an error, Ctrl-C, a cut or a full disk
//!    changes nothing.
//! 3. File by file, `display-times*`, `store.db`, `state.db`: the second name becomes
//!    `<file>.replaced-<n>`, then one rename puts the new file over the first name, which holds a
//!    whole store at every moment, the old or the new.
//!
//! A run that was cut left at most [`STAGING`], which never holds a file's only name and which the
//! next run removes; the same command again starts over, keeps what is the export's already, and
//! finishes it.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context};
use mesh111::blobs::{BlobHash, ChunkGroup};
use mesh111::keys::{KeyProvider, ModeS, NODE_STATE_KDF_TAG, STORE_KDF_TAG};
use mesh111::store::{self as mesh_store, open_encrypted, StoreError, BLOB_DIR};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::daemon::fabric::times::{TimesFile, MAX_FILE};
use crate::daemon::fabric::{sealer, FABRIC_DIR};
use crate::daemon::state::{self, companion, schema};
use crate::daemon::storage::lock::{self, NodeLock};
use crate::identity::{self, Identity};
use crate::util::fs::{fsync_dir, replace_dir};
use crate::util::toml_text::{self, Limits, MARKS};
use format::ExportReader;

pub mod format;

/// The tar's first entry (§13.1).
const MANIFEST: &str = "manifest.toml";
/// [`Manifest::schema`] of this release.
const SCHEMA: u32 = 1;
/// The most of a manifest that is read.
const MANIFEST_MAX: u64 = 64 * 1024;
/// An import's unfinished files, in the directory they go to (a rename never crosses filesystems).
/// Under `fabric/blobs/` the prefix is mesh111's own: the next open of the store sweeps it.
const STAGING: &str = ".tmp-import";
/// The addressed bytes of a blob, beside its two outboards (`M/blobs.rs`).
const BLOB_DATA: &str = "data";
const TIMES: [TimesFile; 2] = [TimesFile::Ours, TimesFile::Foreign];

/// One of the node's stores.
struct Kind {
    /// In the manifest.
    name: &'static str,
    /// Under the root, and in the tar.
    dir: &'static str,
    file: &'static str,
    /// Its key's tag (§2.7 S1).
    tag: &'static [u8],
    /// The newest `user_version` this build writes.
    newest: i64,
}

const FABRIC: Kind = Kind {
    name: "fabric",
    dir: FABRIC_DIR,
    file: mesh_store::DB_FILE,
    tag: STORE_KDF_TAG,
    newest: mesh_store::schema::SCHEMA_VERSION,
};
const NODE_STATE: Kind = Kind {
    name: "node_state",
    dir: state::DIR,
    file: state::DB_FILE,
    tag: NODE_STATE_KDF_TAG,
    newest: schema::SCHEMA_VERSION,
};
const KINDS: [&Kind; 2] = [&FABRIC, &NODE_STATE];

impl Kind {
    /// `fabric/store.db`, the name in the tar and in every message.
    fn rel(&self) -> String {
        format!("{}/{}", self.dir, self.file)
    }

    fn path(&self, root: &Path) -> PathBuf {
        root.join(self.dir).join(self.file)
    }

    fn staged(&self, root: &Path) -> PathBuf {
        root.join(self.dir).join(STAGING).join(self.file)
    }
}

/// `manifest.toml` (§13.1).
#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    schema: u32,
    node_id: String,
    /// The release that wrote it.
    release: String,
    /// By [`Kind::name`], the names of the release manifest's `[stores]` (§13.6 (5)).
    stores: BTreeMap<String, StoreLine>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoreLine {
    user_version: i64,
    bytes: u64,
}

impl Manifest {
    fn kinds(&self) -> impl Iterator<Item = (&'static Kind, &StoreLine)> {
        KINDS
            .into_iter()
            .filter_map(|k| Some((k, self.stores.get(k.name)?)))
    }
}

/// A parsed `111 store …`.
#[derive(Debug, PartialEq, Eq)]
pub enum StoreCmd {
    Export { out: PathBuf },
    Import { from: PathBuf },
}

/// `export --out <file>` or `import --from <file>`, nothing else.
pub fn parse(args: &[String]) -> anyhow::Result<StoreCmd> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let file = |flag: &str| match args[1..] {
        [f, file] if f == flag && !file.is_empty() => Some(PathBuf::from(file)),
        [one] => one
            .strip_prefix(flag)
            .and_then(|r| r.strip_prefix('='))
            .filter(|file| !file.is_empty())
            .map(PathBuf::from),
        _ => None,
    };
    let cmd = match args.first() {
        Some(&"export") => file("--out").map(|out| StoreCmd::Export { out }),
        Some(&"import") => file("--from").map(|from| StoreCmd::Import { from }),
        _ => None,
    };
    cmd.context("usage: 111 store export --out <file> | 111 store import --from <file>")
}

/// Run a verb on this node's root (§13.2).
pub fn run(cmd: &StoreCmd) -> anyhow::Result<()> {
    stop::watch();
    let root = crate::util::paths::root();
    let said = match cmd {
        StoreCmd::Export { out } => export(&root, out),
        StoreCmd::Import { from } => import(&root, from),
    }?;
    // The work is done: a terminal or a pipe that is gone makes no failure of it, as `println!` would.
    let _ = io::stdout().write_all(said.as_bytes());
    Ok(())
}

/// The stopped node a verb works on: its lock, its identity and its stores' keys.
struct Node {
    root: PathBuf,
    identity: Identity,
    keys: ModeS,
    _lock: NodeLock,
}

impl Node {
    fn take(root: &Path) -> anyhow::Result<Node> {
        let lock = lock::try_take(root)?;
        let identity = identity::load(&root.join("identity"))?;
        Ok(Node {
            root: root.to_path_buf(),
            keys: sealer::node_state_keys(&identity)?,
            identity,
            _lock: lock,
        })
    }

    /// §2.7 S2: no epoch decision, the clean record untouched. Creates an absent file.
    fn open(&self, db: &Path, kind: &Kind) -> Result<Connection, StoreError> {
        open_encrypted(db, &self.keys.key_for(kind.tag)?)
    }
}

fn user_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, "user_version", |r| r.get(0))
}

/// Close `conn` with every commit in the one file: `wal_checkpoint(TRUNCATE)`, which answers a row,
/// not an error, when it could not finish.
fn fold(conn: Connection, db: &Path) -> Result<(), StoreError> {
    // Beside the file SQLite resolved (a link's target).
    let db = conn
        .path()
        .filter(|p| !p.is_empty())
        .map_or_else(|| db.to_path_buf(), PathBuf::from);
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    conn.close().map_err(|(_, e)| e)?;
    let left = lstat(&companion(&db, "-wal"))?.is_some_and(|m| m.len() > 0);
    if busy != 0 || left {
        return Err(io::Error::other("another process has the store open").into());
    }
    Ok(())
}

/// What is at `path` itself, a link not followed; `None` when nothing is.
fn lstat(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn is_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// Answers what to print.
fn export(root: &Path, out: &Path) -> anyhow::Result<String> {
    let node = Node::take(root)?;
    // Refused by `write_file` too; here before a store is touched.
    ensure!(
        lstat(out)?.is_none(),
        "{} exists; an export never replaces a file",
        out.display()
    );

    let mut stores = BTreeMap::new();
    let mut blobs = Vec::new();
    for kind in KINDS {
        let db = kind.path(root);
        // A file of 0 bytes is a first open that stopped: it holds nothing, and an open writes to it.
        if lstat(&db)?.is_none() || fs::metadata(&db).is_ok_and(|m| m.is_file() && m.len() == 0) {
            continue;
        }
        let line = (|| -> anyhow::Result<Option<StoreLine>> {
            let conn = node.open(&db, kind)?;
            match schema::held(&conn)? {
                schema::Held::Unwritten => return Ok(None),
                schema::Held::Unversioned => bail!("it holds tables but no schema version"),
                schema::Held::Versioned => {}
            }
            let user_version = user_version(&conn)?;
            if kind.name == FABRIC.name {
                blobs = kept_blobs(&conn)?;
            }
            fold(conn, &db)?;
            let bytes = fs::metadata(&db)?.len();
            Ok(Some(StoreLine {
                user_version,
                bytes,
            }))
        })()
        .with_context(|| format!("{} cannot be read, so nothing was exported", kind.rel()))?;
        if let Some(line) = line {
            stores.insert(kind.name.to_string(), line);
        }
    }
    ensure!(!stores.is_empty(), "this node has no store to export yet");

    let manifest = Manifest {
        schema: SCHEMA,
        node_id: node.identity.node_id_hex(),
        release: crate::cli::BUILD_VERSION.to_string(),
        stores,
    };
    let fabric = root.join(FABRIC_DIR);
    let mut lost = 0usize;
    format::write_file(out, node.identity.keyset(), |w| {
        let mut tar = tar::Builder::new(w);
        let text = toml::to_string(&manifest).map_err(io::Error::other)?;
        put(&mut tar, MANIFEST, text.len() as u64, text.as_bytes())?;
        for (kind, line) in manifest.kinds() {
            let db = File::open(kind.path(root))?;
            put(&mut tar, &kind.rel(), line.bytes, db)?;
        }
        if manifest.stores.contains_key(FABRIC.name) {
            for name in TIMES.map(TimesFile::name) {
                let at = fabric.join(name);
                // The daemon reads no larger one, and no link.
                if lstat(&at)?.is_some_and(|m| m.is_file() && m.len() <= MAX_FILE) {
                    put_file(&mut tar, &format!("{FABRIC_DIR}/{name}"), &at)?;
                }
            }
        }
        for hash in &blobs {
            let hex = hash.to_hex();
            let dir = fabric.join(BLOB_DIR).join(&hex);
            if !is_file(&dir.join(BLOB_DATA)) {
                lost += 1;
                continue;
            }
            for file in blob_files().filter(|f| is_file(&dir.join(f))) {
                let name = format!("{FABRIC_DIR}/{BLOB_DIR}/{hex}/{file}");
                put_file(&mut tar, &name, &dir.join(file))?;
            }
        }
        tar.into_inner().map(drop)
    })
    .with_context(|| out.display().to_string())?;

    let mut said = String::new();
    for (kind, line) in manifest.kinds() {
        said += &format!("exported {} ({} bytes)\n", kind.rel(), line.bytes);
    }
    if !blobs.is_empty() {
        said += &format!("exported attachments: {}\n", blobs.len() - lost);
    }
    if lost > 0 {
        said += &format!("attachments in fabric/store.db that this disk no longer holds: {lost}\n");
    }
    said += &format!(
        "{} opens only on this node, or on one restored from its words\n",
        out.display()
    );
    Ok(said)
}

/// The blobs an export carries (§13.1): a row that is there and cannot be fetched again, the
/// complement of what pruning evicts first (`M/store/prune.rs`).
fn kept_blobs(conn: &Connection) -> rusqlite::Result<Vec<BlobHash>> {
    conn.prepare(
        "SELECT hash FROM blobs WHERE present = 1 AND NOT (public = 1 AND refetchable = 1)",
    )?
    .query_map([], |r| r.get(0).map(BlobHash))?
    .collect()
}

/// The files of a blob's directory.
fn blob_files() -> impl Iterator<Item = &'static str> {
    std::iter::once(BLOB_DATA).chain(ChunkGroup::ALL.map(ChunkGroup::file_name))
}

fn put_file(tar: &mut tar::Builder<impl Write>, name: &str, path: &Path) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let len = file.metadata()?.len();
    put(tar, name, len, file)
}

/// One plain entry of exactly `len` bytes.
fn put(
    tar: &mut tar::Builder<impl Write>,
    name: &str,
    len: u64,
    from: impl Read,
) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(len);
    header.set_mode(0o600);
    header.set_mtime(0);
    tar.append_data(&mut header, name, Exactly { from, left: len })
}

/// `left` bytes of `from`, or an error: a tar entry cut short would shift every one after it.
struct Exactly<R> {
    from: R,
    left: u64,
}

impl<R: Read> Read for Exactly<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        stop::check()?;
        let want = usize::try_from(self.left).map_or(buf.len(), |left| left.min(buf.len()));
        let n = self.from.read(&mut buf[..want])?;
        if n == 0 && want > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// A file whose reads end when the verb is asked to stop.
struct Watched(File);

impl Read for Watched {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        stop::check()?;
        self.0.read(buf)
    }
}

impl Seek for Watched {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

/// Answers what to print.
fn import(root: &Path, from: &Path) -> anyhow::Result<String> {
    let node = Node::take(root)?;
    clear_staging(root)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(from)
        .with_context(|| from.display().to_string())?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "{} is not a file", from.display());
    let export = ExportReader::open(Watched(file), node.identity.keyset())
        .with_context(|| format!("{}: nothing was imported", from.display()))?;

    let mut moves = Vec::new();
    let done = stage(&node, export, meta.len()).and_then(|manifest| {
        moves = ready(&node, &manifest)?;
        moves.iter().try_for_each(Move::swap)?;
        Ok(manifest)
    });
    let cleared = clear_staging(root);
    let manifest = done.with_context(|| match moves.iter().all(Move::unmoved) {
        true => "the import stopped and nothing was replaced",
        false => "the import stopped before its end: run the same command again",
    })?;
    let mut said = String::new();
    for (kind, _) in manifest.kinds() {
        said += &format!("imported {}\n", kind.rel());
    }
    for aside in moves.iter().filter(|m| m.was.is_some()).map(|m| &m.aside) {
        let name = aside.strip_prefix(root).unwrap_or(aside);
        said += &format!("kept what was there as {}\n", name.display());
    }
    if let Err(e) = cleared {
        said += &format!("the import's temporary files stay until the next one: {e}\n");
    }
    said += "Start the node again: sudo systemctl start 111node\n";
    Ok(said)
}

/// Where imports stage under `root`.
fn staging_dirs(root: &Path) -> [PathBuf; 3] {
    let fabric = root.join(FABRIC_DIR);
    [
        fabric.join(BLOB_DIR).join(STAGING),
        fabric.join(STAGING),
        root.join(state::DIR).join(STAGING),
    ]
}

/// Remove what an import that was cut left: copies of an export's files and second names of files
/// that are in place, never the only name of one.
fn clear_staging(root: &Path) -> io::Result<()> {
    for dir in staging_dirs(root) {
        match fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// What a tar entry may be, by its whole name.
enum Part<'n> {
    Store(&'static Kind),
    Times(TimesFile),
    Blob { hex: &'n str, file: &'static str },
}

impl<'n> Part<'n> {
    fn of(name: &'n str) -> Option<Part<'n>> {
        if let Some(kind) = KINDS.into_iter().find(|k| k.rel() == name) {
            return Some(Part::Store(kind));
        }
        let rest = name.strip_prefix(FABRIC_DIR)?.strip_prefix('/')?;
        if let Some(times) = TIMES.into_iter().find(|t| t.name() == rest) {
            return Some(Part::Times(times));
        }
        let (hex, file) = rest
            .strip_prefix(BLOB_DIR)?
            .strip_prefix('/')?
            .split_once('/')?;
        let file = blob_files().find(|f| *f == file)?;
        // Its one spelling: the store looks a blob up by lower-case hex.
        (BlobHash::from_hex(hex)?.to_hex() == hex).then_some(Part::Blob { hex, file })
    }

    fn staged(&self, root: &Path) -> PathBuf {
        let fabric = root.join(FABRIC_DIR);
        match self {
            Part::Store(kind) => kind.staged(root),
            Part::Times(times) => fabric.join(STAGING).join(times.name()),
            Part::Blob { hex, file } => fabric.join(BLOB_DIR).join(STAGING).join(hex).join(file),
        }
    }
}

/// Unpack a verified export beside its places and check each store there (§13.1, §13.2). Nothing in
/// place is read for a decision or written.
fn stage(node: &Node, export: impl Read, bytes: u64) -> anyhow::Result<Manifest> {
    let mut tar = tar::Archive::new(export);
    // Raw: an entry is what its own header says; long names and extensions are refused as entries.
    let mut entries = tar.entries()?.raw(true);
    let first = entries.next().context("the export is empty")??;
    let manifest = read_manifest(first, node)?;
    room(&node.root, &manifest, bytes)?;
    for entry in entries {
        let mut entry = entry?;
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let size = entry.size();
        let plain = entry.header().entry_type() == tar::EntryType::Regular;
        let part = Part::of(&name).filter(|_| plain).with_context(|| {
            format!("the export holds {name:?}, which this release cannot place")
        })?;
        let fits = match &part {
            Part::Store(k) => manifest.stores.get(k.name).is_some_and(|l| l.bytes == size),
            Part::Times(_) => size <= MAX_FILE,
            Part::Blob { .. } => true,
        };
        ensure!(fits, "{name} of the export has a wrong size");
        write_new(&part.staged(&node.root), &mut entry, size).with_context(|| name.clone())?;
        reach()?;
    }
    for (kind, line) in manifest.kinds() {
        check(node, kind, line).with_context(|| format!("{} of the export", kind.rel()))?;
        reach()?;
    }
    Ok(manifest)
}

/// Refuse early what the disk cannot hold. What is unpacked is about as large as the export; the old
/// stores stay, and each is copied first where the system refuses a second name for it.
fn room(root: &Path, manifest: &Manifest, export: u64) -> anyhow::Result<()> {
    let Some(free) = free(root) else {
        return Ok(());
    };
    let mut need = export;
    for (kind, _) in manifest.kinds() {
        let (live, probe) = (kind.path(root), second_name(&kind.staged(root)));
        let Some(old) = lstat(&live)? else {
            continue;
        };
        private_dir(&probe)?;
        if link(&live, &probe).is_ok() {
            fs::remove_file(&probe)?;
        } else {
            // Its WAL is folded into it before it is copied.
            let wal = lstat(&companion(&live, "-wal"))?.map_or(0, |m| m.len());
            need = need.saturating_add(old.len()).saturating_add(wal);
        }
    }
    ensure!(
        free > need,
        "not enough free space: the import needs {need} bytes and {free} are free"
    );
    Ok(())
}

fn read_manifest(mut entry: tar::Entry<'_, impl Read>, node: &Node) -> anyhow::Result<Manifest> {
    ensure!(
        *entry.path_bytes() == *MANIFEST.as_bytes() && entry.size() <= MANIFEST_MAX,
        "the export does not start with a manifest"
    );
    let mut text = String::new();
    entry.read_to_string(&mut text)?;
    #[derive(Deserialize)]
    struct Head {
        schema: u32,
    }
    let limits = Limits::of(MANIFEST_MAX as usize, MARKS);
    let head: Head = toml_text::read(&text, limits).context("the export's manifest")?;
    ensure!(
        head.schema == SCHEMA,
        "the export has layout {}; this release reads layout {SCHEMA}: update this node first",
        head.schema
    );
    let manifest: Manifest = toml_text::read(&text, limits).context("the export's manifest")?;
    ensure!(
        manifest.node_id == node.identity.node_id_hex(),
        "the export is another node's"
    );
    ensure!(
        !manifest.stores.is_empty() && manifest.kinds().count() == manifest.stores.len(),
        "the export names a store this release does not know: update this node first"
    );
    for (kind, line) in manifest.kinds() {
        ensure!(
            line.user_version <= kind.newest,
            "{} was written by a newer release (schema {}; this one reads up to {}): update this node \
             first",
            kind.rel(),
            line.user_version,
            kind.newest
        );
    }
    Ok(manifest)
}

/// The directory of `path`, made where it is not there.
fn private_dir(path: &Path) -> io::Result<()> {
    path.parent().map_or(Ok(()), |dir| {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)
    })
}

/// `size` bytes in a new private file, synced. A name twice in one export is refused.
fn write_new(path: &Path, from: &mut impl Read, size: u64) -> io::Result<()> {
    private_dir(path)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if io::copy(from, &mut file)? != size {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    file.sync_all()
}

/// A staged store may take a store's place: it opens with this node's key at the version the manifest
/// names and `quick_check` finds nothing. The fabric store is made ready for a first open.
fn check(node: &Node, kind: &Kind, line: &StoreLine) -> anyhow::Result<()> {
    let db = kind.staged(&node.root);
    ensure!(is_file(&db), "is named by the manifest and missing");
    let mut conn = node.open(&db, kind)?;
    ensure!(
        line.user_version > 0 && user_version(&conn)? == line.user_version,
        "has another schema version than the manifest says"
    );
    let verdict: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    ensure!(verdict == "ok", "is damaged: {verdict}");
    if kind.name == FABRIC.name {
        make_first_open(&mut conn, &node.root.join(FABRIC_DIR).join(BLOB_DIR))?;
    }
    fold(conn, &db)?;
    File::open(&db)?.sync_all()?;
    Ok(())
}

/// §13.2: the imported fabric store's first open must mint a new epoch, or it would give new content
/// a sequence number its peers have already seen; so it carries no clean record (`FULL`, before it
/// has the store's name). A public object the export left out and this disk does not hold is marked
/// absent, so it is fetched again (`M/store/blobs.rs`: never a row that points at a missing file).
fn make_first_open(conn: &mut Connection, blobs: &Path) -> rusqlite::Result<()> {
    let left_out: Vec<BlobHash> = conn
        .prepare("SELECT hash FROM blobs WHERE present = 1 AND public = 1 AND refetchable = 1")?
        .query_map([], |r| r.get(0).map(BlobHash))?
        .collect::<Result<_, _>>()?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM settings WHERE key = 'clean'", [])?;
    for hash in left_out {
        if !is_file(&blobs.join(hash.to_hex()).join(BLOB_DATA)) {
            tx.execute("UPDATE blobs SET present = 0 WHERE hash = ?1", [hash.0])?;
        }
    }
    tx.commit()
}

/// Everything that comes before the first replaced file (the module doc's step 2).
fn ready(node: &Node, manifest: &Manifest) -> anyhow::Result<Vec<Move>> {
    // `fabric/` and `node/` are new on a restored node.
    let _ = fsync_dir(&node.root);
    let mut moves = Vec::new();
    for (kind, _) in manifest.kinds() {
        let placed = fold_old(node, kind)?;
        reach()?;
        let dir = node.root.join(kind.dir);
        // The fabric store is also its display times, placed before it (§13.1).
        let mut files = Vec::new();
        if kind.name == FABRIC.name {
            let times = TIMES.map(TimesFile::name).into_iter();
            files.extend(times.filter(|f| !same(&dir.join(STAGING).join(f), &dir.join(f))));
        }
        if !placed {
            files.push(kind.file);
        }
        let n = next_aside(&dir, &files)?;
        for file in files {
            moves.push(Move::ready(&dir, file, n)?);
            reach()?;
        }
    }
    // The last moment to stop: from here on the import runs to its end.
    stop::check()?;
    if manifest.stores.contains_key(FABRIC.name) {
        place_blobs(&node.root.join(FABRIC_DIR).join(BLOB_DIR))?;
    }
    Ok(moves)
}

/// Fold the store in place into its one file before it gives up its name: SQLite looks for a WAL
/// beside the name it opens. One that will never open (damaged, another key's) keeps its WAL, which
/// moves with it; a failure that may pass (a full disk) refuses the import. Answers whether the store
/// is the export's already, as after an import that was cut once it had placed it.
fn fold_old(node: &Node, kind: &Kind) -> anyhow::Result<bool> {
    let db = kind.path(&node.root);
    if lstat(&db)?.is_none() {
        return Ok(false);
    }
    let folded = node.open(&db, kind).and_then(|conn| {
        let staged = node.open(&kind.staged(&node.root), kind);
        let placed = staged.is_ok_and(|staged| same_store(&conn, &staged).unwrap_or(false));
        fold(conn, &db)?;
        Ok(placed)
    });
    match folded {
        Err(e) if !state::Reason::of_open(&e).is_sticky() => {
            Err(e).with_context(|| format!("{} could not be closed", kind.rel()))
        }
        folded => Ok(folded.unwrap_or(false)),
    }
}

/// Whether the store in place holds what the staged one does, row by row, and is sound. Their bytes
/// differ though one export made both: SQLCipher writes a page under a fresh IV.
fn same_store(live: &Connection, staged: &Connection) -> rusqlite::Result<bool> {
    let same = |sql: &str| -> rusqlite::Result<bool> {
        let (mut a, mut b) = (live.prepare(sql)?, staged.prepare(sql)?);
        let columns = a.column_count();
        let (mut a, mut b) = (a.query([])?, b.query([])?);
        loop {
            let (a, b) = match (a.next()?, b.next()?) {
                (Some(a), Some(b)) => (a, b),
                (a, b) => return Ok(a.is_none() && b.is_none()),
            };
            for i in 0..columns {
                if a.get_ref(i)? != b.get_ref(i)? {
                    return Ok(false);
                }
            }
        }
    };
    for sql in [
        "PRAGMA user_version",
        "PRAGMA page_count",
        "SELECT * FROM sqlite_master",
    ] {
        if !same(sql)? {
            return Ok(false);
        }
    }
    // `settings` first: it is small, and a fabric store that was used since differs there.
    let tables: Vec<String> = live
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name <> 'settings'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for table in tables {
        if !same(&format!("SELECT * FROM \"{}\"", table.replace('"', "\"\"")))? {
            return Ok(false);
        }
    }
    let verdict: String = live.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    Ok(verdict == "ok")
}

/// Move the staged blob files in. One that is there already is the same bytes: a blob's name is its
/// hash.
fn place_blobs(blobs: &Path) -> anyhow::Result<()> {
    let from = blobs.join(STAGING);
    if lstat(&from)?.is_none() {
        return Ok(());
    }
    let names: Vec<_> = fs::read_dir(&from)?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<Result<_, _>>()?;
    for name in names {
        let (src, dest) = (from.join(&name), blobs.join(&name));
        let len = |p: &Path| {
            lstat(p)
                .ok()
                .flatten()
                .filter(|m| m.is_file())
                .map(|m| m.len())
        };
        if blob_files().all(|f| {
            let staged = len(&src.join(f));
            staged.is_none() || staged == len(&dest.join(f))
        }) {
            continue;
        }
        fsync_dir(&src)?;
        replace_dir(&src, &dest)?;
        reach()?;
    }
    Ok(())
}

/// Whether two `display-times` files hold the same bytes, or neither is there.
fn same(a: &Path, b: &Path) -> bool {
    let read = |p: &Path| match lstat(p) {
        Ok(None) => Some(None),
        Ok(Some(m)) if m.is_file() && m.len() <= MAX_FILE => fs::read(p).ok().map(Some),
        _ => None,
    };
    read(a).is_some_and(|a| Some(a) == read(b))
}

/// `<file>.replaced-<n>`.
fn aside_name(live: &Path, n: u64) -> PathBuf {
    companion(live, &format!(".replaced-{n}"))
}

/// The `n` of a name `<file>.replaced-<n>` or its `-wal`.
fn aside_number(name: &OsStr, file: &str) -> Option<u64> {
    let n = name
        .to_str()?
        .strip_prefix(file)?
        .strip_prefix(".replaced-")?;
    let n = n.strip_suffix("-wal").unwrap_or(n);
    n.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| n.parse().ok())?
}

/// Whether `<live>.replaced-<n>` is the very file at `live`: an import was cut between the two
/// renames of [`Move::swap`]. Not where both names have a WAL: neither may take the other's.
fn is_second_name(live: &Path, n: u64) -> io::Result<bool> {
    let aside = aside_name(live, n);
    let kept = inode(&aside)?;
    let has_wal = |p: &Path| lstat(&companion(p, "-wal")).map(|m| m.is_some_and(|m| m.len() > 0));
    Ok(kept.is_some() && kept == inode(live)? && !(has_wal(live)? && has_wal(&aside)?))
}

/// The next `n` in `dir`: above every one that `files` already have, but for a second name of a file
/// still in place, so that what an import sets aside has one number though it was cut.
fn next_aside(dir: &Path, files: &[&str]) -> anyhow::Result<u64> {
    let mut last = 0;
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        for file in files {
            match aside_number(&name, file) {
                Some(n) if !is_second_name(&dir.join(file), n)? => last = last.max(n),
                _ => {}
            }
        }
    }
    last.checked_add(1).context("no free .replaced-<n> name")
}

/// One file an import replaces, or takes away where the export has none.
struct Move {
    live: PathBuf,
    /// Staged; not there when the export has no such file.
    new: PathBuf,
    /// The staged second name of the file at `live`, and the name it is kept under.
    old: PathBuf,
    aside: PathBuf,
    /// The file at `live`.
    was: Option<Inode>,
}

type Inode = (u64, u64);

fn inode(path: &Path) -> io::Result<Option<Inode>> {
    Ok(lstat(path)?.map(|m| (m.dev(), m.ino())))
}

/// Where a file's second name waits, beside the staged file that replaces it.
fn second_name(staged: &Path) -> PathBuf {
    companion(staged, ".old")
}

impl Move {
    /// Give the file in place its second name. Nothing in place changes.
    fn ready(dir: &Path, file: &str, n: u64) -> io::Result<Move> {
        let (live, new) = (dir.join(file), dir.join(STAGING).join(file));
        let old = second_name(&new);
        let was = inode(&live)?;
        let mut aside = aside_name(&live, n);
        if was.is_some() {
            match already_aside(dir, &live)? {
                Some(name) => aside = name,
                None => keep(&live, &old)?,
            }
        }
        Ok(Move {
            live,
            new,
            old,
            aside,
            was,
        })
    }

    /// Whether the file in place is still the one [`Move::ready`] found.
    fn unmoved(&self) -> bool {
        inode(&self.live).is_ok_and(|live| live == self.was)
    }

    /// The two renames. An error before the second leaves the file in place as it was, under its one
    /// name; a cut between them leaves it a second one, which the next import finds.
    fn swap(&self) -> anyhow::Result<()> {
        let dir = self.live.parent().context("a file in a directory")?;
        let [wal, aside_wal] = [&self.live, &self.aside].map(|p| companion(p, "-wal"));
        let swapped = (|| -> anyhow::Result<()> {
            if lstat(&self.old)?.is_some() {
                fs::rename(&self.old, &self.aside)?;
                reach()?;
            }
            // Only a store that does not open still has these. SQLite would replay the WAL into the
            // new file.
            match lstat(&wal)? {
                Some(m) if m.len() > 0 => fs::rename(&wal, &aside_wal)?,
                Some(_) => fs::remove_file(&wal)?,
                None => {}
            }
            match fs::remove_file(companion(&self.live, "-shm")) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            // On disk before the first name goes.
            fsync_dir(dir)?;
            reach()?;
            match lstat(&self.new)? {
                Some(_) => fs::rename(&self.new, &self.live)?,
                None => fs::remove_file(&self.live)?,
            }
            Ok(())
        })();
        if swapped.is_err() && self.unmoved() {
            let _ = fs::rename(&aside_wal, &wal);
            let _ = fs::rename(&self.aside, &self.old);
        }
        swapped?;
        fsync_dir(dir)?;
        reach()?;
        Ok(())
    }
}

/// The name a cut import kept the file at `live` under already.
fn already_aside(dir: &Path, live: &Path) -> io::Result<Option<PathBuf>> {
    let file = live.file_name().and_then(OsStr::to_str).unwrap_or_default();
    for entry in fs::read_dir(dir)? {
        match aside_number(&entry?.file_name(), file) {
            Some(n) if is_second_name(live, n)? => return Ok(Some(aside_name(live, n))),
            _ => {}
        }
    }
    Ok(None)
}

/// Give the file at `live` the second name `old`: a hard link, or a synced copy where the system
/// refuses links (Android's app storage).
fn keep(live: &Path, old: &Path) -> io::Result<()> {
    if link(live, old).is_ok() {
        return Ok(());
    }
    let mut from = Watched(File::open(live)?);
    let size = from.0.metadata()?.len();
    write_new(old, &mut from, size)
}

/// Ctrl-C, `kill` and a closed terminal. The first asks: an export then removes its unfinished file,
/// an import that has replaced nothing its staged ones. A second one ends the verb at once.
mod stop {
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};

    static ASKED: AtomicBool = AtomicBool::new(false);

    extern "C" fn ask(_: libc::c_int) {
        ASKED.store(true, Ordering::Relaxed);
    }

    pub fn watch() {
        let handler: extern "C" fn(libc::c_int) = ask;
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: both structs are plain data, valid when zeroed and live for the calls; the
            // handler only stores to an atomic.
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                let known = libc::sigaction(signal, std::ptr::null(), &mut old) == 0;
                if known && old.sa_sigaction == libc::SIG_IGN {
                    continue; // `nohup`, a background job
                }
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = handler as libc::sighandler_t;
                new.sa_flags = libc::SA_RESTART | libc::SA_RESETHAND;
                libc::sigaction(signal, &new, std::ptr::null_mut());
            }
        }
    }

    /// Not `Interrupted`, which `io::copy` retries.
    pub fn check() -> io::Result<()> {
        if ASKED.load(Ordering::Relaxed) {
            return Err(io::Error::other("stopped"));
        }
        Ok(())
    }
}

/// Between two steps of an import that change the disk.
#[cfg(not(test))]
fn reach() -> io::Result<()> {
    Ok(())
}

/// The free bytes under `root`.
#[cfg(not(test))]
fn free(root: &Path) -> Option<u64> {
    crate::daemon::fabric::disk_space(root).map(|disk| disk.free)
}

#[cfg(not(test))]
use std::fs::hard_link as link;

#[cfg(test)]
use tests::{free, link, reach};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::service::Ops;
    use crate::daemon::state::{Durability, NodeState};
    use mesh111::store::{Class, OpenParams, Store};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Output};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// `<k>:kill` or `<k>:fail`: how the child process below ends at the import's k-th step.
    const CUT: &str = "NODE111_TEST_IMPORT_CUT";
    const FROM: &str = "NODE111_TEST_IMPORT_FROM";
    /// Set where the child's system refuses hard links.
    const NO_LINKS: &str = "NODE111_TEST_IMPORT_NO_LINKS";
    /// The free bytes the child sees.
    const FREE: &str = "NODE111_TEST_IMPORT_FREE";

    pub(super) fn link(from: &Path, to: &Path) -> io::Result<()> {
        if std::env::var_os(NO_LINKS).is_some() {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        fs::hard_link(from, to)
    }

    pub(super) fn free(_: &Path) -> Option<u64> {
        std::env::var(FREE).ok().map(|free| free.parse().unwrap())
    }

    pub(super) fn reach() -> io::Result<()> {
        static STEPS: AtomicU32 = AtomicU32::new(0);
        let Ok(cut) = std::env::var(CUT) else {
            return Ok(());
        };
        let (k, how) = cut.split_once(':').unwrap();
        if k.parse() != Ok(STEPS.fetch_add(1, Ordering::Relaxed) + 1) {
            return Ok(());
        }
        if how == "kill" {
            // SAFETY: SIGKILL to this very process.
            unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
            std::thread::park();
        }
        Err(io::Error::from_raw_os_error(libc::ENOSPC))
    }

    /// Not a test by itself: the import the tests cut, in a process of its own.
    #[test]
    fn child() {
        let Ok(from) = std::env::var(FROM) else {
            return;
        };
        if let Err(e) = import(&crate::util::paths::root(), Path::new(&from)) {
            eprintln!("111: {e:#}");
            std::process::exit(1);
        }
    }

    /// An import in a process of its own.
    fn run_import(root: &Path, from: &Path, env: &[(&str, &str)]) -> Output {
        Command::new(std::env::current_exe().unwrap())
            .args(["store_export::tests::child", "--exact", "--nocapture"])
            .env("NODE111_ROOT", root)
            .env(FROM, from)
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }

    /// `cut` at every step, until it answers that the import ran to its end.
    fn at_every_step(cut: impl Fn(u32) -> bool + Sync) {
        let next = AtomicU32::new(1);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| while cut(next.fetch_add(1, Ordering::Relaxed)) {});
            }
        });
        assert!(next.into_inner() > 20, "the steps are not reached");
    }

    /// A root with an identity and nothing else.
    fn root() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("state")).unwrap();
        identity::generate(&t.path().join("identity")).unwrap();
        t
    }

    fn keys(root: &Path) -> ModeS {
        sealer::node_state_keys(&identity::load(&root.join("identity")).unwrap()).unwrap()
    }

    fn open_fabric(root: &Path) -> Store {
        let params = OpenParams {
            announce_last: 7,
            restore_floor_set: false,
        };
        let dir = root.join(FABRIC_DIR);
        Store::open_with(&dir, &keys(root), &params).unwrap().0
    }

    /// Both stores, the display times and one attachment, each saying `text`; the fabric store open.
    fn fill(root: &Path, text: &str) -> Store {
        let mut fabric = open_fabric(root);
        fabric.record_epoch(7).unwrap();
        fabric
            .blob_put_private(text.as_bytes(), Class::Human)
            .unwrap();
        for name in TIMES.map(TimesFile::name) {
            fs::write(root.join(FABRIC_DIR).join(name), text).unwrap();
        }
        let conn = open_encrypted(&FABRIC.path(root), &keys(root).store_key().unwrap()).unwrap();
        let sql = "INSERT INTO settings (key, value) VALUES ('test', ?1)";
        conn.execute(sql, [text]).unwrap();
        NodeState::new(root, &keys(root))
            .write(Durability::Full, |w| {
                Ops::new(w).put("heal/test", "text", "closed", text.as_bytes())
            })
            .unwrap();
        fabric
    }

    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for e in fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            let to = to.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                copy(&e.path(), &to);
            } else if !e.file_name().to_string_lossy().ends_with("-shm") {
                fs::copy(e.path(), to).unwrap();
            }
        }
    }

    /// What the store file `db` says, with every attachment it lists on disk.
    fn says(root: &Path, kind: &Kind, db: &Path) -> String {
        assert!(is_file(db), "{} is missing", db.display());
        let conn = open_encrypted(db, &keys(root).key_for(kind.tag).unwrap()).unwrap();
        if kind.name != FABRIC.name {
            let sql = "SELECT CAST(body AS TEXT) FROM records";
            return conn.query_row(sql, [], |r| r.get(0)).unwrap();
        }
        let blobs = root.join(FABRIC_DIR).join(BLOB_DIR);
        for hash in kept_blobs(&conn).unwrap() {
            assert!(
                is_file(&blobs.join(hash.to_hex()).join(BLOB_DATA)),
                "{hash}"
            );
        }
        let sql = "SELECT value FROM settings WHERE key = 'test'";
        let text: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        let sql = "SELECT count(*) FROM settings WHERE key = 'clean'";
        let clean: i64 = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        assert!(text != "new" || clean == 0, "keeps its epoch");
        text
    }

    /// What the set-aside copies of `kind` say.
    fn asides(root: &Path, kind: &Kind) -> Vec<String> {
        let dir = root.join(kind.dir);
        let mut said: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| !n.to_string_lossy().contains("-wal"))
            .filter_map(|n| aside_number(&n, kind.file))
            .map(|n| says(root, kind, &aside_name(&dir.join(kind.file), n)))
            .collect();
        said.sort();
        said
    }

    /// What a display-times file and its set-aside copy say.
    fn times(root: &Path, file: TimesFile) -> [Option<String>; 2] {
        let live = root.join(FABRIC_DIR).join(file.name());
        [live.clone(), aside_name(&live, 1)].map(|p| fs::read_to_string(p).ok())
    }

    /// The import is through: both stores and the display times are the export's (it has no foreign
    /// ones), and what they replaced is kept whole, once.
    fn assert_imported(root: &Path, at: &str) {
        for kind in KINDS {
            assert_eq!(says(root, kind, &kind.path(root)), "new", "{at}");
            assert_eq!(asides(root, kind), ["old"], "{at}: {}", kind.rel());
        }
        let [old, new] = ["old", "new"].map(|s| Some(s.to_string()));
        assert_eq!(times(root, TimesFile::Ours), [new, old.clone()], "{at}");
        assert_eq!(times(root, TimesFile::Foreign), [None, old], "{at}");
        assert_nothing_staged(root, at);
    }

    fn assert_nothing_staged(root: &Path, at: &str) {
        assert!(staging_dirs(root).iter().all(|d| !d.exists()), "{at}");
    }

    /// An import that ended at some step left every name whole. Before its first rename, over
    /// `display-times`, nothing has changed; one that failed kept no second name of a file in place.
    fn assert_whole(root: &Path, failed: bool, at: &str) {
        let old = Some("old".to_string());
        let [ours, foreign] = TIMES.map(|file| times(root, file));
        let started = ours[0] != old;
        for [live, kept] in [&ours, &foreign] {
            assert!(*live == old || *kept == old, "{at}: {live:?} {kept:?}");
            assert!(!failed || (*live == old) == kept.is_none(), "{at}");
        }
        assert!(started || foreign == [old, None], "{at}: {foreign:?}");
        for kind in KINDS {
            let (live, kept) = (says(root, kind, &kind.path(root)), asides(root, kind));
            match live.as_str() {
                "old" if failed || !started => assert!(kept.is_empty(), "{at}: {}", kind.rel()),
                "old" => assert!(kept.len() <= 1, "{at}: {kept:?}"),
                _ => assert_eq!((live.as_str(), kept), ("new", vec!["old".into()]), "{at}"),
            }
        }
    }

    /// An export that says `new`, and beside it the root it came from as a crash left it saying
    /// `old`: its last commits in the WALs. The export has no foreign display times.
    fn before() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = root();
        let (dir, node) = (tempfile::tempdir().unwrap(), t.path());
        let (file, old) = (dir.path().join("new.111"), dir.path().join("old"));
        fill(node, "new").close(7).unwrap();
        fs::remove_file(node.join(FABRIC_DIR).join(TimesFile::Foreign.name())).unwrap();
        export(node, &file).unwrap();
        for kind in KINDS {
            fs::remove_dir_all(node.join(kind.dir)).unwrap();
        }
        let open = fill(node, "old");
        let conn = open_encrypted(&NODE_STATE.path(node), &{
            keys(node).key_for(NODE_STATE_KDF_TAG).unwrap()
        })
        .unwrap();
        conn.execute("UPDATE records SET wall = 'later'", [])
            .unwrap();
        copy(node, &old);
        for kind in KINDS {
            let wal = companion(&kind.path(&old), "-wal");
            assert!(fs::metadata(wal).unwrap().len() > 0);
        }
        drop((open, conn));
        (dir, file, old)
    }

    /// Killed at any step, the node has two whole stores, each the old or the new one, and the same
    /// command finishes, whether or not the node ran in between. Failed at any step, it says so,
    /// leaves nothing staged, and finishes the same way, with hard links and without.
    #[test]
    fn an_import_cut_anywhere_leaves_whole_stores_and_a_second_run_finishes() {
        let (dir, file, old) = before();
        let cut = |k: u32, how: &str, system: &[(&str, &str)]| -> bool {
            let at = format!("{how} at step {k} {system:?}");
            let node = dir.path().join(format!("{how}-{k}-{}", system.len()));
            copy(&old, &node);
            let step = format!("{k}:{how}");
            let out = run_import(&node, &file, &[system, &[(CUT, &step)]].concat());
            if out.status.success() {
                assert_imported(&node, &at);
                return false;
            }
            let err = String::from_utf8_lossy(&out.stderr);
            assert_whole(&node, how == "fail", &at);
            if how == "kill" {
                assert_eq!(out.status.signal(), Some(libc::SIGKILL), "{at}: {err}");
                let ran = dir.path().join(format!("ran-{k}"));
                copy(&node, &ran);
                open_fabric(&ran).record_epoch(8).unwrap();
                NodeState::new(&ran, &keys(&ran)).load_totals().unwrap();
                import(&ran, &file).unwrap();
                for kind in KINDS {
                    assert_eq!(says(&ran, kind, &kind.path(&ran)), "new", "{at}");
                    assert!(asides(&ran, kind).contains(&"old".into()), "{at}");
                }
                assert_nothing_staged(&ran, &at);
            } else {
                assert!(err.contains("No space left"), "{at}: {err}");
                let started = times(&node, TimesFile::Ours)[0].as_deref() != Some("old");
                let says = |text| err.contains(text);
                assert_eq!(says("nothing was replaced"), !started, "{at}: {err}");
                assert_eq!(says("run the same command again"), started, "{at}: {err}");
                assert_nothing_staged(&node, &at);
            }
            let out = run_import(&node, &file, system);
            assert!(out.status.success(), "{at}: {out:?}");
            assert_imported(&node, &at);
            fs::remove_dir_all(&node).unwrap();
            true
        };
        at_every_step(|k| {
            cut(k, "kill", &[]) | cut(k, "fail", &[]) | cut(k, "fail", &[(NO_LINKS, "1")])
        });
    }

    /// A damaged store in place is replaced too, its WAL kept beside it and never beside the new one,
    /// nor taken from it by an import that fails.
    #[test]
    fn a_store_that_does_not_open_is_set_aside_with_its_wal() {
        let (dir, file, old) = before();
        let damaged = vec![7; 8192];
        fs::write(FABRIC.path(&old), &damaged).unwrap();
        let commits = fs::read(companion(&FABRIC.path(&old), "-wal")).unwrap();
        at_every_step(|k| {
            let mut cut = false;
            for how in ["kill", "fail"] {
                let at = format!("{how} at step {k}");
                let node = dir.path().join(format!("{how}-{k}"));
                copy(&old, &node);
                let db = FABRIC.path(&node);
                let held = |p: &Path| (fs::read(p).ok(), fs::read(companion(p, "-wal")).ok());
                let whole = (Some(damaged.clone()), Some(commits.clone()));
                let out = run_import(&node, &file, &[(CUT, &format!("{k}:{how}"))]);
                if !out.status.success() {
                    cut = true;
                    let (live, kept) = (held(&db), held(&aside_name(&db, 1)));
                    let replaced = live.0 != whole.0;
                    assert!(kept == whole || (live == whole && !replaced), "{at}");
                    assert!(
                        !replaced || live.1.is_none(),
                        "{at}: a WAL beside the new store"
                    );
                    assert!(how == "kill" || replaced || kept == (None, None), "{at}");
                    let out = run_import(&node, &file, &[]);
                    assert!(out.status.success(), "{at}: {out:?}");
                }
                assert_eq!(says(&node, &FABRIC, &db), "new", "{at}");
                assert!(held(&aside_name(&db, 1)) == whole, "{at}");
                assert!(held(&aside_name(&db, 2)) == (None, None), "{at}");
                fs::remove_dir_all(&node).unwrap();
            }
            cut
        });
    }

    /// The WAL a cut import moved with the file's second name is not written over by one that came
    /// since.
    #[test]
    fn two_wals_of_one_file_are_both_kept() {
        let (_dir, file, node) = before();
        let db = FABRIC.path(&node);
        fs::write(&db, vec![7; 8192]).unwrap();
        fs::hard_link(&db, aside_name(&db, 1)).unwrap();
        fs::write(companion(&aside_name(&db, 1), "-wal"), b"first").unwrap();
        let commits = fs::read(companion(&db, "-wal")).unwrap();
        import(&node, &file).unwrap();
        for (n, wal) in [(1, &b"first"[..]), (2, &commits)] {
            assert_eq!(fs::read(aside_name(&db, n)).unwrap(), vec![7; 8192]);
            let kept = fs::read(companion(&aside_name(&db, n), "-wal")).unwrap();
            assert!(kept == wal, "{n}");
        }
        assert_eq!(says(&node, &FABRIC, &db), "new");
    }

    /// A store whose rows are the export's but whose index is not sound is replaced.
    #[test]
    fn a_damaged_store_with_the_same_rows_is_replaced() {
        let (_dir, file, node) = before();
        import(&node, &file).unwrap();
        import(&node, &file).unwrap();
        assert_imported(&node, "the same export twice");
        let key = keys(&node).key_for(NODE_STATE_KDF_TAG).unwrap();
        let conn = open_encrypted(&NODE_STATE.path(&node), &key).unwrap();
        // The row leaves, and comes back while its indexes are hidden: they miss it.
        conn.execute_batch(
            "CREATE TEMP TABLE gone AS SELECT * FROM records;
             CREATE TEMP TABLE hidden AS SELECT rowid AS id, * FROM sqlite_master
                 WHERE type = 'index' AND tbl_name = 'records' AND sql IS NOT NULL;
             DELETE FROM records;
             PRAGMA writable_schema = ON;
             DELETE FROM sqlite_master WHERE rowid IN (SELECT id FROM hidden);
             PRAGMA writable_schema = RESET;
             INSERT INTO records SELECT * FROM gone;
             PRAGMA writable_schema = ON;
             INSERT INTO sqlite_master (rowid, type, name, tbl_name, rootpage, sql)
                 SELECT * FROM hidden;
             PRAGMA writable_schema = RESET;",
        )
        .unwrap();
        drop(conn);
        import(&node, &file).unwrap();
        assert_eq!(asides(&node, &NODE_STATE), ["new", "old"]);
        assert_eq!(asides(&node, &FABRIC), ["old"]);
    }

    /// The disk must hold the export, and where hard links are refused a copy of each old store too:
    /// refused before anything is unpacked.
    #[test]
    fn an_import_the_disk_cannot_hold_is_refused_first() {
        let (_dir, file, node) = before();
        let export = fs::metadata(&file).unwrap().len();
        let stores = KINDS.iter().map(|k| k.path(&node));
        let copies: u64 = stores
            .flat_map(|db| [companion(&db, "-wal"), db])
            .map(|p| fs::metadata(p).unwrap().len())
            .sum();
        let import = |free: u64, system: &[(&str, &str)]| {
            let free = free.to_string();
            run_import(&node, &file, &[system, &[(FREE, &free)]].concat())
        };
        for (need, system) in [(export + copies, &[(NO_LINKS, "1")][..]), (export, &[][..])] {
            let out = import(need, system);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success());
            let why = format!("the import needs {need} bytes and {need} are free");
            assert!(
                err.contains(&why) && err.contains("nothing was replaced"),
                "{err}"
            );
            assert_whole(&node, true, &why);
            assert_nothing_staged(&node, &why);
        }
        let out = import(export + 1, &[]);
        assert!(out.status.success(), "{out:?}");
        assert_imported(&node, "enough");
    }

    /// Where the system refuses hard links the old store is copied, never over a name that is taken:
    /// it could be another of the store's own.
    #[test]
    fn a_second_name_is_never_written_over() {
        let t = tempfile::tempdir().unwrap();
        let [live, old] = ["store.db", "store.db.old"].map(|n| t.path().join(n));
        fs::write(&live, b"old").unwrap();
        fs::hard_link(&live, &old).unwrap();
        assert!(keep(&live, &old).is_err());
        assert_eq!(fs::read(&live).unwrap(), b"old");
    }

    /// The number is above every one taken, a store's lone WAL included; other names count nothing.
    #[test]
    fn a_set_aside_name_is_never_taken_twice() {
        let t = tempfile::tempdir().unwrap();
        let files = ["store.db", "display-times"];
        assert_eq!(next_aside(t.path(), &files).unwrap(), 1);
        for (name, next) in [
            ("store.db.replaced-", 1),
            ("store.db.replaced-x", 1),
            ("store.db.damaged-8", 1),
            ("display-times.foreign.replaced-6", 1),
            ("store.db.replaced-99999999999999999999", 1),
            ("store.db.replaced-2", 3),
            ("display-times.replaced-1", 3),
            ("store.db.replaced-10-wal", 11),
        ] {
            fs::write(t.path().join(name), b"").unwrap();
            assert_eq!(next_aside(t.path(), &files).unwrap(), next, "{name}");
        }
    }

    /// An export of this node with these entries after a manifest of `stores`.
    fn forged(node: &Path, stores: &str, entries: &[(&str, tar::EntryType, &[u8])]) -> PathBuf {
        let id = identity::load(&node.join("identity")).unwrap();
        let manifest = format!(
            "schema = 1\nnode_id = \"{}\"\nrelease = \"dev\"\n{stores}",
            id.node_id_hex()
        );
        let out = node.join("state/forged.111");
        let _ = fs::remove_file(&out);
        format::write_file(&out, id.keyset(), |w| {
            let mut tar = tar::Builder::new(w);
            put(
                &mut tar,
                MANIFEST,
                manifest.len() as u64,
                manifest.as_bytes(),
            )?;
            for (name, kind, data) in entries {
                let mut header = tar::Header::new_gnu();
                header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
                header.set_entry_type(*kind);
                header.set_size(data.len() as u64);
                header.set_cksum();
                tar.append(&header, *data)?;
            }
            tar.into_inner().map(drop)
        })
        .unwrap();
        out
    }

    /// An entry is a whole name this release knows, once, or the import is refused: no path of an
    /// export leads anywhere else, and nothing in place is touched.
    #[test]
    fn an_entry_that_is_not_a_store_file_is_refused() {
        use tar::EntryType::{GNULongName, Regular, Symlink};
        let t = root();
        fill(t.path(), "old").close(7).unwrap();
        let hash = "ab".repeat(32);
        let blob = format!("fabric/blobs/{hash}/data");
        let upper = blob.replace(&hash, &hash.to_uppercase());
        let store = "[stores.fabric]\nuser_version = 5\nbytes = 3\n";
        let good = ("fabric/store.db", Regular, &b"abc"[..]);
        let mut cases = vec![
            (
                store,
                vec![good, (&blob, Regular, b"x"), (&blob, Regular, b"y")],
                "File exists",
            ),
            (store, vec![(good.0, Regular, b"abcd")], "wrong size"),
            (
                store,
                vec![("node/state.db", Regular, b"abc")],
                "wrong size",
            ),
            (store, vec![], "missing"),
            (store, vec![good], "wrong store key"),
            (store, vec![good, (&upper, Regular, b"x")], "cannot place"),
            (
                store,
                vec![good, ("fabric/display-times", Symlink, b"")],
                "cannot place",
            ),
            (
                store,
                vec![good, (&blob, GNULongName, b"../../x")],
                "cannot place",
            ),
            ("[stores]\n", vec![], "does not know"),
            (
                "[stores.other]\nuser_version = 1\nbytes = 1\n",
                vec![],
                "does not know",
            ),
        ];
        for name in [
            "../state/x",
            "/etc/x",
            "fabric/blobs/../store.db",
            "fabric/blobs/data",
            "fabric/store.db-wal",
            "fabric/settings",
            "node/lock",
            "identity/keyset",
        ] {
            cases.push((store, vec![good, (name, Regular, b"x")], "cannot place"));
        }
        for (stores, entries, why) in cases {
            let e = import(t.path(), &forged(t.path(), stores, &entries)).unwrap_err();
            let e = format!("{e:#}");
            assert!(
                e.contains(why) && e.contains("nothing was replaced"),
                "{entries:?}: {e}"
            );
            assert!(staging_dirs(t.path()).iter().all(|d| !d.exists()));
            for kind in KINDS {
                assert_eq!(says(t.path(), kind, &kind.path(t.path())), "old");
                assert!(asides(t.path(), kind).is_empty());
            }
        }
    }

    #[test]
    fn the_verbs_take_one_file_each() {
        let parse = |line: &str| {
            let args: Vec<_> = line.split(' ').map(String::from).collect();
            super::parse(&args).ok()
        };
        let (out, from) = (PathBuf::from("/m/x.111"), PathBuf::from("x"));
        for line in ["export --out /m/x.111", "export --out=/m/x.111"] {
            assert_eq!(parse(line), Some(StoreCmd::Export { out: out.clone() }));
        }
        assert_eq!(parse("import --from x"), Some(StoreCmd::Import { from }));
        for line in [
            "",
            "export",
            "export --out",
            "export --out=",
            "export --out ",
            "export --outx",
            "export --from x",
            "export x",
            "export --out a b",
            "import --out x",
            "restore --from x",
        ] {
            assert_eq!(parse(line), None, "{line:?}");
        }
    }
}
