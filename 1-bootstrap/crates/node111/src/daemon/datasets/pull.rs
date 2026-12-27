//! Layer 8 row D31 (`os/8-storage/README.md` §7.3 (3) to (5), §5.1 (3), §7.10, §7.11): the pull of one
//! dataset from node origins, one job's work on its caller's thread (row D32's `111d-dataset`).
//!
//! **The order.** The entry's figures, before any request; the sidecar, at exactly its expected
//! length, its name and its root proven before any data byte; then the file, one block a request, each
//! block checked against the sidecar; then the file's own name, its sha256. Only then the sidecar and
//! the file are renamed into `blob/`, in that order, and the holdings index is told.
//!
//! **Nothing unproven gets a final name**, and a name the tree already holds is never written: a held
//! file that is the entry's ends the pull with no data request, one that is not ends it refused.
//!
//! **A stop or a kill between any two steps** costs at most the block being fetched. `<sha256>.part`
//! holds the bytes, `<sha256>.blocks` marks the blocks that passed, each marked after its check.
//! The marks are a hint: those of this boot are trusted. Under another boot (the disk may have taken
//! a mark and not its block, or a block and not its mark) and with no readable marks, every whole
//! block of the `.part` is checked instead. A name that does not match after a resume on trusted marks
//! blames the marks first: only a file whose every block passes its root proves the entry wrong.
//!
//! **Sources** are HTTP origins (§7.10): [`Source`] has no other kind. What a source sends is foreign
//! until it is proven; what it says of itself decides nothing.
//!
//! **Never adds** (§1 rule 2): a buffer beyond the one block a check holds, a thread, an index write
//! per block, a timer. A block costs one write of its bytes, one of its mark, and two reads.

use crate::daemon::datasets::sidecar::{Blocks, Sidecar, SidecarError, OB_LOGS};
use crate::daemon::origin::{is_sha256_hex, BLOB_DIR};
use crate::daemon::relay::metered::{read_boot_id, BOOT_ID_PATH};
use crate::identity::commission::hex;
use crate::util::http::{ByteRange, Fetcher, HttpException, RangeError, Ranged};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::ops::Range;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `state/origin/incoming/` (§5.1): on `blob/`'s filesystem.
pub const INCOMING_DIR: &str = "incoming";
/// The file's bytes, its marks and its sidecar's copy, each `<the file's sha256><suffix>`: named by
/// the file alone, so no entry's sidecar can land on another entry's bytes.
const PART: &str = ".part";
const BLOCKS: &str = ".blocks";
const OUTBOARD: &str = ".outboard";

/// How long a source has to take a connection and to begin an answer (default, measured at build).
const ANSWER_TIME: Duration = Duration::from_secs(20);
/// The longest range asked for: one block of the largest size an entry may name.
const MAX_RANGE: u64 = 1 << (10 + *OB_LOGS.end());
/// How often one source is asked for the same bytes before the next one is (§7.3 (3)(c)).
const TRIES: usize = 2;
/// The bytes hashed between two [`Step::Reading`], and those of one read.
const RUN: u64 = 1024 * 1024;
const CHUNK: u64 = 64 * 1024;
/// Never through a link, never waiting on a pipe, never inherited.
const FLAGS: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

/// What a pull takes from a catalogue entry (§5.3) whose signature is verified (§6.1). Its figures
/// are the publisher's word all the same: each is proven here.
#[derive(Debug, Clone)]
pub struct Entry {
    pub size: u64,
    pub sha256: String,
    pub blake3: blake3::Hash,
    pub ob_log: u8,
    pub outboard_sha256: String,
}

/// One HTTP origin of the job's source list (§7.4).
#[derive(Debug, Clone)]
pub struct Source {
    /// `http(s)://<host>/origin/v1/`.
    pub base: String,
    /// What lets a plain `http://` base pass (§7.3 (2)): the home hub's, or a URL the user typed.
    pub http: Option<HttpException>,
}

/// What the job hears as its pull goes on. Its answer `false` ends the pull there, with
/// [`PullError::Stopped`] and everything proven kept: a pause, a cancel ([`discard`] follows), a
/// metered link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Before every request: `bytes` will be asked of source number `source` of the list, the one in
    /// use from here on (`Job.source`; the metered gate's question, §7.8).
    Ask { source: usize, bytes: u64 },
    /// They came, not yet checked. An `Ask` with none after it failed, some of its bytes moved or
    /// none.
    Came { source: usize, bytes: u64 },
    /// So many bytes of the file are proven and marked: once at the start, then after every block.
    Proven { done: u64 },
    /// Before each stretch of reading back what the disk holds: up to a block, no request.
    Reading,
}

/// Why a pull ended before its file was in the tree. The texts are §7.4's `failed (<reason>)` where it
/// names one.
#[derive(Debug)]
pub enum PullError {
    /// The job answered a [`Step`] with `false`.
    Stopped,
    /// Figures no node takes, or a sidecar that has its name but not the entry's root: the entry
    /// contradicts itself.
    Entry(SidecarError),
    /// Bytes the entry's root vouches for do not have the entry's name, or what a source serves under
    /// the sidecar's name is not the sidecar.
    NameMismatch,
    /// The whole file answered for a range past its start. Nothing of it was written.
    CannotResume,
    /// `incoming/` and `blob/` are on two filesystems: no rename could end this pull.
    OtherFilesystem,
    /// The tree holds a file under one of the entry's names whose bytes no longer have that name. A
    /// pull never replaces it.
    HeldDamaged,
    /// No source answered, or none is listed; one may again.
    Offline,
    /// This source answered 503, and no other had the bytes.
    Busy { source: usize },
    /// Every source answered, none with the bytes: the last one's reason.
    NoSource(String),
    /// The disk did not take, keep or give the bytes (`ENOSPC` among them). What was proven is kept.
    Disk(io::Error),
    /// The file is in the tree, the index was not told: a start's rule puts it right (§5.5).
    Index(io::Error),
}

impl fmt::Display for PullError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PullError::Stopped => f.write_str("stopped"),
            PullError::Entry(e) => write!(f, "the entry is refused: {e}"),
            PullError::NameMismatch => f.write_str("name mismatch"),
            PullError::CannotResume => f.write_str("source cannot resume"),
            PullError::OtherFilesystem => {
                f.write_str("incoming/ and blob/ are not on one filesystem")
            }
            PullError::HeldDamaged => f.write_str("the held file of this name is damaged"),
            PullError::Offline => f.write_str("offline"),
            PullError::Busy { .. } => f.write_str("source busy"),
            PullError::NoSource(why) => write!(f, "no source has it: {why}"),
            PullError::Disk(e) => write!(f, "disk: {e}"),
            PullError::Index(e) => write!(f, "write the holdings index: {e}"),
        }
    }
}

// No `source`: the text carries the cause.
impl std::error::Error for PullError {}

impl From<io::Error> for PullError {
    fn from(e: io::Error) -> PullError {
        PullError::Disk(e)
    }
}

/// One pull of one entry from node origins (§7.3 (3)).
#[derive(Debug, Clone, Copy)]
pub struct Pull<'a> {
    /// `state/origin/`.
    pub origin: &'a Path,
    pub entry: &'a Entry,
    /// In the order they are asked. The one in use stays in use until it fails a block.
    pub sources: &'a [Source],
}

impl Pull<'_> {
    /// Fetch, prove and place the entry's file and its sidecar, resuming what an earlier run of the
    /// same entry left. `on` hears every [`Step`]; `landed` updates the holdings index, once, with
    /// both files in the tree for good. One pull per `sha256` at a time: that is the job queue's to
    /// keep.
    ///
    /// **At a start** a `partial` record whose `blob/<sha256>` exists (§5.5) is settled by this, with no
    /// source, and never by the name's existence alone: an entry may name a blob the tree holds for
    /// something else. It asks for nothing and reads the held file once. `Ok` alone makes the record
    /// `present`. [`PullError::NameMismatch`], [`PullError::HeldDamaged`] and [`PullError::Entry`] are the
    /// job's `failed`. Any other end, [`PullError::Offline`] for a sidecar not here yet among them,
    /// leaves the record `partial` and its job to go on.
    pub fn run(
        &self,
        on: impl FnMut(Step) -> bool,
        landed: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), PullError> {
        self.run_faulty(on, landed, &|_| Ok(()))
    }

    /// [`Pull::run`], with `fault` called at each [`Point`] (a test fails it there; production passes
    /// one that never fails).
    fn run_faulty(
        &self,
        mut on: impl FnMut(Step) -> bool,
        landed: impl FnOnce() -> io::Result<()>,
        fault: &dyn Fn(Point) -> io::Result<()>,
    ) -> Result<(), PullError> {
        let e = self.entry;
        let blocks = Blocks::new(e.size, e.ob_log).map_err(PullError::Entry)?;
        if !is_sha256_hex(&e.sha256) || !is_sha256_hex(&e.outboard_sha256) {
            return Err(PullError::Entry(SidecarError::Name));
        }
        if e.sha256 == e.outboard_sha256 {
            return Err(PullError::NameMismatch); // two lengths, one name
        }
        let (incoming, blob) = (self.origin.join(INCOMING_DIR), self.origin.join(BLOB_DIR));
        for dir in [&incoming, &blob] {
            DirBuilder::new().recursive(true).mode(0o755).create(dir)?;
        }
        if fs::metadata(&incoming)?.dev() != fs::metadata(&blob)?.dev() {
            return Err(PullError::OtherFilesystem);
        }
        let mut run = Run {
            pull: *self,
            blocks,
            blob,
            on: &mut on,
            fault,
            at: 0,
            fetcher: None,
        };
        run.all()?;
        landed().map_err(PullError::Index)
    }
}

/// Delete what a pull of `sha256` left in `state/origin/incoming/` (Cancel, §7.4). The marks go first:
/// none is ever left to speak for bytes that are gone.
pub fn discard(origin: &Path, sha256: &str) -> io::Result<()> {
    if !is_sha256_hex(sha256) {
        return Err(io::Error::new(ErrorKind::InvalidInput, "not a sha256"));
    }
    for suffix in [BLOCKS, PART, OUTBOARD] {
        remove(&own(origin, sha256, suffix))?;
    }
    Ok(())
}

/// What the disk is about to be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Point {
    /// To keep the `.part`, the sidecar's copy, the names in `blob/`.
    SyncPart,
    SyncSidecar,
    SyncNames,
    /// To give one of the two its final name.
    Rename,
}

struct Run<'a> {
    pull: Pull<'a>,
    blocks: Blocks,
    blob: PathBuf,
    on: &'a mut dyn FnMut(Step) -> bool,
    fault: &'a dyn Fn(Point) -> io::Result<()>,
    /// The source in use, and its connection.
    at: usize,
    fetcher: Option<Fetcher>,
}

impl Run<'_> {
    fn all(&mut self) -> Result<(), PullError> {
        let e = self.pull.entry;
        let (sidecar, fetched) = self.sidecar()?;
        let held = open(&self.blob.join(&e.sha256))?;
        let proven = match &held {
            Some(file) => self.held(&sidecar, file),
            None => self.file(&sidecar),
        };
        if matches!(proven, Err(PullError::NameMismatch)) {
            let _ = discard(self.pull.origin, &e.sha256); // left over, it fails the same way again
        }
        proven?;
        // The sidecar first: a file in `blob/` always has its own beside it.
        if fetched {
            let copy = File::open(self.own(OUTBOARD))?;
            self.sync(&copy, Point::SyncSidecar, OUTBOARD)?;
            self.place(OUTBOARD, &e.outboard_sha256)?;
        }
        match held {
            None => self.place(PART, &e.sha256)?,
            Some(_) => self.sync_names()?, // a run killed after its rename may not have
        }
        let _ = discard(self.pull.origin, &e.sha256);
        Ok(())
    }

    fn own(&self, suffix: &str) -> PathBuf {
        own(self.pull.origin, &self.pull.entry.sha256, suffix)
    }

    fn step(&mut self, step: Step) -> Result<(), PullError> {
        match (self.on)(step) {
            true => Ok(()),
            false => Err(PullError::Stopped),
        }
    }

    /// (3)(a): the entry's sidecar, and whether it is this pull's own copy: the one the tree holds, else
    /// the one an earlier run fetched, else a new one. The sidecar of a one-block file is empty and
    /// needs no request.
    fn sidecar(&mut self) -> Result<(Sidecar, bool), PullError> {
        let (e, blocks) = (self.pull.entry, self.blocks);
        let prove = |file| Sidecar::prove(file, &e.outboard_sha256, e.blake3, blocks);
        if let Some(held) = open(&self.blob.join(&e.outboard_sha256))? {
            return match prove(held.try_clone()?) {
                Ok(sidecar) => Ok((sidecar, false)),
                Err(SidecarError::Read(e)) => Err(PullError::Disk(e)),
                Err(e @ SidecarError::RootMismatch) => Err(PullError::Entry(e)),
                Err(_) => Err(self.blame(&held, &e.outboard_sha256)),
            };
        }
        let path = self.own(OUTBOARD);
        if let Some(Ok(sidecar)) = open(&path)?.map(prove) {
            return Ok((sidecar, true));
        }
        let copy = create(&path)?;
        copy.set_len(0)?;
        let len = blocks.sidecar_len();
        let whole = |r: &Ranged| match (r.len, r.total) == (len, len) {
            true => Ok(true),
            false => Err(PullError::NameMismatch),
        };
        let came = match len {
            0 => Ok(()),
            _ => self.fetch(&e.outboard_sha256, 0..len, &copy, whole),
        };
        let proven = came.and_then(|()| {
            prove(copy).map_err(|e| match e {
                SidecarError::Read(e) => PullError::Disk(e),
                SidecarError::RootMismatch => PullError::Entry(e),
                _ => PullError::NameMismatch,
            })
        });
        if matches!(proven, Err(PullError::NameMismatch | PullError::Entry(_))) {
            let _ = remove(&path); // left over, it is proven again and fails again
        }
        Ok((proven?, true))
    }

    /// The tree holds the file's name already: is it the entry's file? One read of it, no request.
    fn held(&mut self, sidecar: &Sidecar, file: &File) -> Result<(), PullError> {
        let mut ours = file.metadata()?.len() == self.pull.entry.size;
        for n in 0..self.blocks.count() {
            ours = ours && self.check(sidecar, file, n)?;
        }
        match ours {
            true => Ok(()),
            false => Err(self.blame(file, &self.pull.entry.sha256)),
        }
    }

    /// Who is wrong when the file held under `name` is not the entry's: the entry, while the held
    /// bytes still have their name.
    fn blame(&mut self, held: &File, name: &str) -> PullError {
        match self.digest(held) {
            Ok(found) if found == name => PullError::NameMismatch,
            Ok(_) => PullError::HeldDamaged,
            Err(e) => e,
        }
    }

    /// (3)(b) to (e): the `.part` whole, synced and proven to be the entry's file.
    fn file(&mut self, sidecar: &Sidecar) -> Result<(), PullError> {
        let e = self.pull.entry;
        let part = create(&self.own(PART))?;
        if part.metadata()?.len() > e.size {
            part.set_len(e.size)?;
        }
        let boot = read_boot_id(Path::new(BOOT_ID_PATH));
        let (mut marks, found) = Marks::open(&self.own(BLOCKS), e, self.blocks, boot.as_deref())?;
        let mut trusted = self.resume(sidecar, &part, &mut marks, found)?;
        let mut done = 0;
        for (n, bytes) in each(self.blocks) {
            done += if marks.has(n) { len(&bytes) } else { 0 };
        }
        // in arrival order, when every block arrives in this run
        let mut name = (done == 0).then(Sha256::new);
        self.step(Step::Proven { done })?;
        loop {
            for (n, bytes) in each(self.blocks) {
                if marks.has(n) {
                    continue;
                }
                let ours = |_: &Ranged| passes(sidecar, &part, n);
                self.fetch(&e.sha256, bytes.clone(), &part, ours)?;
                marks.put(n, true)?;
                done += len(&bytes);
                if let Some(name) = &mut name {
                    feed(&part, bytes, name)?;
                }
                self.step(Step::Proven { done })?;
            }
            self.sync(&part, Point::SyncPart, BLOCKS)?;
            let found = match name.take() {
                Some(name) => hex(&name.finalize()),
                None => self.digest(&part)?,
            };
            if found == e.sha256 {
                return Ok(());
            }
            let before = done;
            if std::mem::take(&mut trusted) {
                for (n, bytes) in each(self.blocks) {
                    if !self.check(sidecar, &part, n)? {
                        marks.put(n, false)?;
                        done -= len(&bytes);
                    }
                }
            }
            if done == before {
                return Err(PullError::NameMismatch);
            }
        }
    }

    /// §7.3 (5): keep of an earlier run's blocks those that are proven, and say whether any is trusted
    /// on its mark alone. `found` is what [`Marks::open`] read.
    fn resume(
        &mut self,
        sidecar: &Sidecar,
        part: &File,
        marks: &mut Marks,
        found: Option<SameBoot>,
    ) -> Result<bool, PullError> {
        let end = part.metadata()?.len();
        let same = found == Some(SameBoot(true));
        let (mut trusted, mut gap) = (false, false);
        for (n, bytes) in each(self.blocks) {
            // a mark past the end speaks for a `.part` that is gone
            let there = bytes.end <= end;
            let marked = same && there && marks.has(n);
            trusted |= marked;
            // under this boot the first unmarked block is the one that was being written
            let look = there && !(same && gap);
            let keep = marked || look && self.check(sidecar, part, n)?;
            gap |= !marked;
            marks.set(n, keep);
        }
        marks.save(found.is_none())?;
        Ok(trusted)
    }

    /// `fsync` one of this pull's files. After one that failed the kernel may hold as clean what the disk
    /// never took, and says so once: the next would pass. So `trust`, which lets a later run do without
    /// fetching or checking those bytes, does not survive it, and the next check reads the disk.
    fn sync(&self, file: &File, point: Point, trust: &str) -> Result<(), PullError> {
        let synced = (self.fault)(point).and_then(|()| file.sync_all());
        if synced.is_err() {
            let _ = remove(&self.own(trust));
            // SAFETY: an open descriptor and three plain integers.
            unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        }
        Ok(synced?)
    }

    fn sync_names(&self) -> io::Result<()> {
        (self.fault)(Point::SyncNames)?;
        File::open(&self.blob)?.sync_all()
    }

    fn check(&mut self, sidecar: &Sidecar, file: &File, n: u64) -> Result<bool, PullError> {
        self.step(Step::Reading)?;
        passes(sidecar, file, n)
    }

    /// The sha256 of what the disk holds as `file`, in one sequential read.
    fn digest(&mut self, file: &File) -> Result<String, PullError> {
        let mut sha256 = Sha256::new();
        let (mut at, end) = (0, file.metadata()?.len());
        while at < end {
            self.step(Step::Reading)?;
            let run = at..end.min(at + RUN);
            at = run.end;
            feed(file, run, &mut sha256)?;
        }
        Ok(hex(&sha256.finalize()))
    }

    /// One range of `blob/<name>` into the same place of `file`, from the source in use: asked once
    /// more when it fails or `good` refuses what came, then of each other source in turn, which stays
    /// in use. A source that is busy (503) is not asked again.
    fn fetch(
        &mut self,
        name: &str,
        range: Range<u64>,
        file: &File,
        good: impl Fn(&Ranged) -> Result<bool, PullError>,
    ) -> Result<(), PullError> {
        let bytes = len(&range);
        let mut offline = self.pull.sources.is_empty();
        let (mut busy, mut why) = (None, String::new());
        for _ in self.pull.sources {
            let source = self.at;
            for _ in 0..TRIES {
                self.step(Step::Ask { source, bytes })?;
                match self.ask(name, range.start, bytes, file)? {
                    Ok(came) => {
                        let bytes = came.len;
                        self.step(Step::Came { source, bytes })?;
                        if good(&came)? {
                            return Ok(());
                        }
                        why = "the bytes are not the file's".into();
                    }
                    Err(RangeError::CannotResume) => return Err(PullError::CannotResume),
                    Err(RangeError::File(e)) => return Err(PullError::Disk(e)),
                    Err(RangeError::Status(503)) => {
                        busy.get_or_insert(source);
                        break;
                    }
                    Err(RangeError::Refused(_)) => {
                        why = "its URL is neither https nor a typed http origin".into();
                        break;
                    }
                    Err(RangeError::Transport(_) | RangeError::Stalled) => offline = true,
                    Err(e) => why = e.to_string(),
                }
            }
            self.at = (source + 1) % self.pull.sources.len();
            self.fetcher = None;
        }
        Err(match busy {
            Some(source) => PullError::Busy { source },
            None if offline => PullError::Offline,
            None => PullError::NoSource(why),
        })
    }

    /// One request to the source in use, on its one connection.
    fn ask(
        &mut self,
        name: &str,
        first: u64,
        len: u64,
        file: &File,
    ) -> Result<Result<Ranged, RangeError>, PullError> {
        let Some(source) = self.pull.sources.get(self.at) else {
            return Err(PullError::Offline);
        };
        let fetcher = match self.fetcher.take() {
            Some(fetcher) => fetcher,
            None => {
                let new = Fetcher::new(ANSWER_TIME, MAX_RANGE);
                let new = new.map_err(|e| PullError::NoSource(format!("{e:#}")))?;
                match source.http {
                    Some(exception) => new.allowing_http(exception),
                    None => new,
                }
            }
        };
        let url = format!("{}/{BLOB_DIR}/{name}", source.base.trim_end_matches('/'));
        let range = ByteRange {
            first,
            len,
            if_range: None, // the name is the version
        };
        let came = fetcher.get_to_file(&url, range, file, first);
        self.fetcher = Some(fetcher);
        Ok(came)
    }

    /// Give a proven and synced file its final name, unless the tree holds that name (§5.1 (3)). The
    /// rename itself decides, for a release admission writes `blob/` from another thread. Only on a
    /// filesystem that has no such rename does a look before it, and there both files hold the bytes
    /// the name was proven for.
    fn place(&self, suffix: &str, name: &str) -> io::Result<()> {
        let (from, to) = (self.own(suffix), self.blob.join(name));
        let placed = (self.fault)(Point::Rename).and_then(|()| rename_new(&from, &to));
        match placed.map_err(|e| (e.raw_os_error(), e)) {
            Ok(()) | Err((Some(libc::EEXIST), _)) => {}
            Err((Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP), _)) => {
                match fs::symlink_metadata(&to) {
                    Ok(_) => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => fs::rename(&from, &to)?,
                    Err(e) => return Err(e),
                }
            }
            Err((_, e)) => return Err(e),
        }
        self.sync_names()
    }
}

/// `renameat2(…, RENAME_NOREPLACE)` by number, musl's libc having no wrapper for it: `AlreadyExists` when
/// anything is at `to`. Not a link and an unlink: a kill between them would leave a held file's bytes
/// writable under a name of this pull's own.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes());
    let (from, to) = (c(from)?, c(to)?);
    // SAFETY: two NUL-terminated paths that outlive the call; the kernel only reads them.
    let r = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    match r {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// `linux/fs.h`.
const RENAME_NOREPLACE: libc::c_uint = 1;

/// Whether readable marks were written under the boot this run is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SameBoot(bool);

/// `<sha256>.blocks` (§5.1, §7.3 (5)): which blocks of the `.part` passed their check, one bit each,
/// after a header with the boot id of the run that last wrote it and the entry's figures, without
/// which the bits mean nothing.
#[derive(Debug)]
struct Marks {
    file: File,
    head: [u8; HEAD],
    bits: Vec<u8>,
}

const MAGIC: &[u8; 8] = b"111blk\0\x01";
/// The boot id's place in the header: zeros where the kernel gives none, which no run trusts.
const BOOT: Range<usize> = 8..44;
const HEAD: usize = 85;

impl Marks {
    /// The marks at `path`, `None` when they are not there, cut, or of other figures. Nothing is
    /// written before [`Marks::save`].
    fn open(
        path: &Path,
        entry: &Entry,
        blocks: Blocks,
        boot: Option<&str>,
    ) -> io::Result<(Marks, Option<SameBoot>)> {
        let mut head = [0; HEAD];
        head[..BOOT.start].copy_from_slice(MAGIC);
        let boot = boot.filter(|id| id.len() == BOOT.len());
        if let Some(id) = boot {
            head[BOOT].copy_from_slice(id.as_bytes());
        }
        head[44..52].copy_from_slice(&entry.size.to_le_bytes());
        head[52] = entry.ob_log;
        head[53..].copy_from_slice(entry.blake3.as_bytes());

        let file = create(path)?;
        let mut bits = vec![0; blocks.count().div_ceil(8) as usize];
        let mut was = [0; HEAD];
        let ours = file.metadata()?.len() == (HEAD + bits.len()) as u64
            && file.read_exact_at(&mut was, 0).is_ok()
            && was[..BOOT.start] == head[..BOOT.start]
            && was[BOOT.end..] == head[BOOT.end..]
            && file.read_exact_at(&mut bits, HEAD as u64).is_ok();
        let same = SameBoot(boot.is_some() && was[BOOT] == head[BOOT]);
        Ok((Marks { file, head, bits }, ours.then_some(same)))
    }

    fn has(&self, n: u64) -> bool {
        self.bits[(n / 8) as usize] & (1 << (n % 8)) != 0
    }

    fn set(&mut self, n: u64, proven: bool) {
        let bit = 1 << (n % 8);
        let byte = &mut self.bits[(n / 8) as usize];
        *byte = if proven { *byte | bit } else { *byte & !bit };
    }

    /// Set or clear one mark on disk: one byte, written whole or not at all.
    fn put(&mut self, n: u64, proven: bool) -> io::Result<()> {
        self.set(n, proven);
        let byte = n / 8;
        let bits = &self.bits[byte as usize..=byte as usize];
        self.file.write_all_at(bits, HEAD as u64 + byte)
    }

    /// Every mark, then the header that vouches for them: cut short in between, the file still has
    /// its old header (the marks of another boot, checked again) or, when it is `new`, none.
    fn save(&self, new: bool) -> io::Result<()> {
        if new {
            self.file.set_len(0)?;
        }
        self.file.write_all_at(&self.bits, HEAD as u64)?;
        self.file.write_all_at(&self.head, 0)
    }
}

/// Is block `n` of `file` the entry's? The sidecar was proven when it was opened: one that fails now
/// changed on the disk, and the next run fetches it again.
fn passes(sidecar: &Sidecar, file: &File, n: u64) -> Result<bool, PullError> {
    sidecar.check_block(file, n).map_err(|e| match e {
        SidecarError::Read(e) => PullError::Disk(e),
        e => PullError::Disk(io::Error::new(ErrorKind::InvalidData, e)),
    })
}

/// Every block and its bytes, front to back.
fn each(blocks: Blocks) -> impl Iterator<Item = (u64, Range<u64>)> {
    (0..blocks.count()).filter_map(move |n| Some((n, blocks.bytes(n)?)))
}

fn len(range: &Range<u64>) -> u64 {
    range.end - range.start
}

/// `range` of `file` into `sha256`, as the disk holds it.
fn feed(file: &File, range: Range<u64>, sha256: &mut Sha256) -> io::Result<()> {
    let mut buf = [0; CHUNK as usize];
    let mut at = range.start;
    while at < range.end {
        let run = (range.end - at).min(CHUNK);
        let run = &mut buf[..run as usize];
        file.read_exact_at(run, at)?;
        sha256.update(&*run);
        at += run.len() as u64;
    }
    Ok(())
}

fn own(origin: &Path, sha256: &str, suffix: &str) -> PathBuf {
    origin.join(INCOMING_DIR).join(format!("{sha256}{suffix}"))
}

fn regular(file: File) -> io::Result<File> {
    match file.metadata()?.is_file() {
        true => Ok(file),
        false => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "not a regular file",
        )),
    }
}

/// The regular file at `path`, or `None` when nothing is there.
fn open(path: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new().read(true).custom_flags(FLAGS).open(path);
    match file {
        Ok(file) => regular(file).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The regular file at `path` to read and write, made when nothing is there; its bytes are kept.
fn create(path: &Path) -> io::Result<File> {
    let mut how = OpenOptions::new();
    how.read(true).write(true).create(true).truncate(false);
    regular(how.mode(0o644).custom_flags(FLAGS).open(path)?)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    //! What a run does when the disk fails it, or another thread writes `blob/`, at one [`Point`]. No
    //! source is listed here: what would be fetched ends the run `Offline`. The rest of the row's tests
    //! are in `tests/datasets_pull.rs`.
    use super::*;
    use crate::daemon::datasets::sidecar::hash_pass;
    use std::cell::{Cell, RefCell};

    const MIB: usize = 1024 * 1024;

    /// `state/origin/` with every byte of a dataset of three blocks in `incoming/`, and no marks.
    struct Node {
        dir: tempfile::TempDir,
        entry: Entry,
    }

    impl Node {
        fn new() -> Node {
            let mut data = vec![0; 2 * MIB + 99];
            let noise = blake3::Hasher::new_derive_key("a dataset");
            noise.finalize_xof().fill(&mut data);
            let blocks = Blocks::new(data.len() as u64, 10).unwrap();
            let mut sidecar = Vec::new();
            let hashes = hash_pass(&data[..], blocks, &mut sidecar, |_| true).unwrap();
            let node = Node {
                dir: tempfile::tempdir().unwrap(),
                entry: Entry {
                    size: data.len() as u64,
                    sha256: hashes.sha256,
                    blake3: hashes.blake3,
                    ob_log: 10,
                    outboard_sha256: hashes.outboard_sha256,
                },
            };
            for dir in [INCOMING_DIR, BLOB_DIR] {
                fs::create_dir(node.dir.path().join(dir)).unwrap();
            }
            fs::write(node.own(PART), &data).unwrap();
            fs::write(node.own(OUTBOARD), &sidecar).unwrap();
            node
        }

        fn own(&self, suffix: &str) -> PathBuf {
            own(self.dir.path(), &self.entry.sha256, suffix)
        }

        fn blob(&self) -> [PathBuf; 2] {
            let blob = self.dir.path().join(BLOB_DIR);
            [&self.entry.outboard_sha256, &self.entry.sha256].map(|name| blob.join(name))
        }

        fn held(&self) -> [bool; 2] {
            self.blob().map(|path| path.exists())
        }

        /// How the run ended, how many reads back it made, and whether the index was told.
        fn run(
            &self,
            fault: impl Fn(Point) -> io::Result<()>,
        ) -> (Result<(), PullError>, usize, bool) {
            let (mut readings, landed) = (0, Cell::new(false));
            let pull = Pull {
                origin: self.dir.path(),
                entry: &self.entry,
                sources: &[],
            };
            let on = |step| {
                readings += usize::from(step == Step::Reading);
                true
            };
            let land = || {
                landed.set(true);
                Ok(())
            };
            let r = pull.run_faulty(on, land, &fault);
            (r, readings, landed.get())
        }
    }

    fn fails(at: Point) -> impl Fn(Point) -> io::Result<()> {
        move |point| match point == at {
            true => Err(io::Error::from_raw_os_error(libc::EIO)),
            false => Ok(()),
        }
    }

    /// A failed `fsync` is told once. The next one passes over bytes the disk never took, so nothing that
    /// was only proven in the page cache may still be trusted then: the sidecar's copy is fetched again,
    /// the file's blocks are checked again.
    #[test]
    fn what_a_failed_fsync_covered_is_not_trusted_again() {
        let node = Node::new();
        let (r, _, landed) = node.run(fails(Point::SyncSidecar));
        assert!(matches!(r, Err(PullError::Disk(_))), "{r:?}");
        assert!(!landed && node.held() == [false; 2]);
        assert!(!node.own(OUTBOARD).exists(), "a copy the disk refused");
        assert!(node.own(PART).exists() && node.own(BLOCKS).exists());
        let (r, ..) = node.run(|_| Ok(()));
        assert!(matches!(r, Err(PullError::Offline)), "asked for: {r:?}");
        assert_eq!(node.held(), [false; 2]);

        let node = Node::new();
        let (r, _, landed) = node.run(fails(Point::SyncPart));
        assert!(matches!(r, Err(PullError::Disk(_))), "{r:?}");
        assert!(!landed && node.held() == [false; 2]);
        assert!(node.own(PART).exists() && !node.own(BLOCKS).exists());
        let (r, readings, landed) = node.run(|_| Ok(()));
        r.unwrap();
        assert_eq!(readings, 3 + 3, "every block, then the name");
        assert!(landed && node.held() == [true; 2]);
    }

    /// The index hears of files whose names the disk has, also when an earlier run made the renames.
    #[test]
    fn the_index_is_told_after_the_names_are_synced() {
        let node = Node::new();
        let points = RefCell::new(Vec::new());
        let note = |point| {
            points.borrow_mut().push(point);
            Ok(())
        };
        let (r, _, landed) = node.run(note);
        r.unwrap();
        assert!(landed && node.held() == [true; 2]);
        let file = [Point::SyncPart];
        let named = [Point::Rename, Point::SyncNames];
        let order = [&file[..], &[Point::SyncSidecar], &named, &named].concat();
        assert_eq!(*points.borrow(), order);

        let (r, _, landed) = node.run(fails(Point::SyncNames));
        assert!(matches!(r, Err(PullError::Disk(_))) && !landed, "{r:?}");
        let (r, _, landed) = node.run(|_| Ok(()));
        r.unwrap();
        assert!(landed);
    }

    /// §5.1 (3): a name that appears in the tree at the very moment of the rename is kept, and the pull's
    /// own file discarded; a filesystem without the exclusive rename places by a look and a plain one.
    #[test]
    fn a_name_taken_at_the_rename_is_never_replaced() {
        let node = Node::new();
        let (r, _, landed) = node.run(|point| match point {
            Point::Rename => node.blob().iter().try_for_each(|p| fs::write(p, b"theirs")),
            _ => Ok(()),
        });
        r.unwrap();
        assert!(landed);
        for path in node.blob() {
            assert_eq!(fs::read(path).unwrap(), b"theirs");
        }
        assert!(!node.own(PART).exists() && !node.own(OUTBOARD).exists());

        let without = |point| match point {
            Point::Rename => Err(io::Error::from_raw_os_error(libc::EINVAL)),
            _ => Ok(()),
        };
        let node = Node::new();
        let (r, _, landed) = node.run(without);
        r.unwrap();
        assert!(landed && node.held() == [true; 2]);
        let node = Node::new();
        let [_, file] = node.blob();
        let (r, ..) = node.run(|point| match point {
            Point::SyncPart => fs::write(&file, b"theirs"),
            _ => without(point),
        });
        r.unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"theirs");

        // nor does any other failure of the rename end in a file without its sidecar
        let node = Node::new();
        let (r, _, landed) = node.run(fails(Point::Rename));
        assert!(matches!(r, Err(PullError::Disk(_))) && !landed, "{r:?}");
        assert_eq!(node.held(), [false; 2]);
    }
}
