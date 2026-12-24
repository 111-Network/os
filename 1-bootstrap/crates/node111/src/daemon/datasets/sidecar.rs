//! Layer 8 row D23 (`os/8-storage/README.md` §5.2 (1) to (4), §5.6; §22 D9): a dataset's sidecar and
//! the one hash pass.
//!
//! **The sidecar** is the bao-tree post-order outboard at `ob_log` ([`default_ob_log`]), one more
//! blob named by its own sha256. That name is an address: what proves a sidecar is the entry's
//! BLAKE3 root, and what proves a block is the sidecar. [`Blocks`] turns the signed `size` and
//! `ob_log` into the one length a sidecar may have and refuses the figures no node takes, before a
//! byte is asked for or read.
//!
//! **Hostile until it verifies.** [`Sidecar::open`] takes 64 hex digits for a name and nothing else,
//! follows no link and opens nothing but a regular file of exactly that length; the bytes then pass
//! their name and the root (`valid_outboard_ranges`). A [`Sidecar`] exists only after both.
//! [`Sidecar::check_block`] (`valid_ranges`) walks from the root again for every block, so a sidecar
//! changed on disk afterwards passes no block, and is told from a bad block.
//!
//! **The pass** ([`hash_file`], [`hash_pass`]) reads the data once, front to back, for sha256, BLAKE3
//! and the sidecar together. The file may be gigabytes and another program may be writing it: no
//! lock is taken, the hashes speak for the bytes that were read, and a file whose length or times
//! moved meanwhile is refused. The caller sees every run of bytes as it is hashed, and stops the
//! pass there: that is its cancel, its progress and its copy.
//!
//! **Never adds** (§1 rule 2): a crate, or a buffer beyond one block per pass or check (16 MiB at
//! `ob_log` 14, 4 MiB at 12), which bao-tree holds. The sidecar streams out as the pass goes and is
//! read 64 B at a time.

use crate::daemon::origin::is_sha256_hex;
use crate::identity::commission::hex;
use bao_tree::io::outboard::PostOrderOutboard;
use bao_tree::io::sync::{outboard_post_order, valid_outboard_ranges, valid_ranges};
use bao_tree::{BaoTree, BlockSize, ChunkNum, ChunkRanges};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, Write};
use std::ops::{Range, RangeInclusive};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

/// The largest sidecar any node takes (§5.2 (2); default, measured at build).
pub const SIDECAR_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// The block sizes an entry may name, as the log2 of a block's 1 KiB chunks (§5.3 `ob_log`).
pub const OB_LOGS: RangeInclusive<u8> = 10..=16;
/// From this size on a file gets 16 MiB blocks (§5.2 (1), §22 D9).
const LARGE_FILE: u64 = 1024 * 1024 * 1024;
/// One hash pair of the outboard.
const PAIR: u64 = 64;
/// The most bytes one read of the pass takes, so how soon it can be stopped.
const RUN: usize = 1024 * 1024;
/// How long before the first read [`hash_file`] takes the file's times: over the coarsest step they
/// are kept in (2 s on FAT), so no later write can leave them as they were.
const SETTLE: Duration = Duration::from_millis(2_100);
/// How often the caller can stop that wait.
const ASK: Duration = Duration::from_millis(100);

/// The block size a new sidecar gets (§5.2 (1)): 16 MiB for files of 1 GiB and more, 4 MiB below.
pub const fn default_ob_log(size: u64) -> u8 {
    if size >= LARGE_FILE {
        14
    } else {
        12
    }
}

/// Why a sidecar, a block size or a pass was refused.
#[derive(Debug)]
pub enum SidecarError {
    /// `ob_log` is outside [`OB_LOGS`].
    BlockSize(u8),
    /// A dataset of no bytes: it has no block, and §5.2 (2)'s rule no length for it.
    Empty,
    /// The sidecar would be this long, over [`SIDECAR_MAX_BYTES`].
    TooLarge(u64),
    /// A sidecar's name that is not 64 lowercase hex digits. Never quoted: it is foreign.
    Name,
    /// A link, a directory, a device or a pipe.
    NotAFile,
    /// The file's length is not the signed one, or the one the signed figures give.
    Length { expected: u64, found: u64 },
    /// The sidecar's bytes do not hash to its name (`failed (name mismatch)`, §7.4).
    NameMismatch,
    /// The sidecar is not the one of the entry's BLAKE3 root.
    RootMismatch,
    /// The data ended early or went on past its length, or its file changed while it was read.
    Changed,
    /// The caller stopped the pass.
    Stopped,
    /// The data or the sidecar could not be read.
    Read(io::Error),
    /// The new sidecar could not be written.
    Write(io::Error),
}

impl fmt::Display for SidecarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SidecarError::BlockSize(n) => write!(
                f,
                "block size {n} is outside {} to {}",
                OB_LOGS.start(),
                OB_LOGS.end()
            ),
            SidecarError::Empty => f.write_str("the file is empty"),
            SidecarError::TooLarge(n) => write!(
                f,
                "its sidecar would be {n} bytes, over the limit of {SIDECAR_MAX_BYTES}"
            ),
            SidecarError::Name => f.write_str("the sidecar's name is not a sha256"),
            SidecarError::NotAFile => f.write_str("not a regular file"),
            SidecarError::Length { expected, found } => {
                write!(f, "{found} bytes long where {expected} are expected")
            }
            SidecarError::NameMismatch => {
                f.write_str("name mismatch: the sidecar's bytes do not hash to its name")
            }
            SidecarError::RootMismatch => f.write_str("the sidecar does not belong to this file"),
            SidecarError::Changed => {
                f.write_str("the file changed while it was read, or is not of its stated length")
            }
            SidecarError::Stopped => f.write_str("stopped"),
            SidecarError::Read(e) => write!(f, "read: {e}"),
            SidecarError::Write(e) => write!(f, "write the sidecar: {e}"),
        }
    }
}

// No `source`: the text carries the cause, and `111` prints the whole chain.
impl std::error::Error for SidecarError {}

/// A file's blocks, from the signed `size` and `ob_log`: figures every node takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blocks {
    size: u64,
    ob_log: u8,
}

impl Blocks {
    /// Refused: a block size outside [`OB_LOGS`], an empty file, and a sidecar over
    /// [`SIDECAR_MAX_BYTES`] (§5.2 (2)).
    pub fn new(size: u64, ob_log: u8) -> Result<Blocks, SidecarError> {
        if !OB_LOGS.contains(&ob_log) {
            return Err(SidecarError::BlockSize(ob_log));
        }
        if size == 0 {
            return Err(SidecarError::Empty);
        }
        let blocks = Blocks { size, ob_log };
        match blocks.sidecar_len() {
            n if n > SIDECAR_MAX_BYTES => Err(SidecarError::TooLarge(n)),
            _ => Ok(blocks),
        }
    }

    /// The bytes of one block, the last one excepted.
    const fn block(&self) -> u64 {
        1 << (10 + self.ob_log)
    }

    /// How many blocks the file has: at least one.
    pub const fn count(&self) -> u64 {
        self.size.div_ceil(self.block())
    }

    /// The exact length of the file's sidecar: `(ceil(size / 2^(10 + ob_log)) − 1) × 64` (§5.2 (2)).
    pub const fn sidecar_len(&self) -> u64 {
        (self.count() - 1) * PAIR
    }

    /// The bytes of block `n`, or `None` past the last one.
    pub fn bytes(&self, n: u64) -> Option<Range<u64>> {
        (n < self.count()).then(|| {
            let start = n * self.block();
            start..(start + self.block()).min(self.size)
        })
    }

    fn tree(&self) -> BaoTree {
        BaoTree::new(self.size, BlockSize::from_chunk_log(self.ob_log))
    }
}

/// A sidecar proven against its name and its entry's root.
#[derive(Debug)]
pub struct Sidecar {
    blocks: Blocks,
    outboard: PostOrderOutboard<File>,
}

impl Sidecar {
    /// Open and prove the sidecar held in `dir` under its own sha256.
    pub fn open(
        dir: &Path,
        outboard_sha256: &str,
        root: blake3::Hash,
        blocks: Blocks,
    ) -> Result<Sidecar, SidecarError> {
        if !is_sha256_hex(outboard_sha256) {
            return Err(SidecarError::Name);
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(dir.join(outboard_sha256))
            .map_err(|e| match e.raw_os_error() {
                Some(libc::ELOOP) => SidecarError::NotAFile,
                _ => SidecarError::Read(e),
            })?;
        Sidecar::prove(file, outboard_sha256, root, blocks)
    }

    /// Prove an open file to be the sidecar of `root`: its length, then its name, then every hash
    /// pair up to the root. The sidecar of a one-block file is empty and says nothing of its root:
    /// the one block's check does.
    pub fn prove(
        mut file: File,
        outboard_sha256: &str,
        root: blake3::Hash,
        blocks: Blocks,
    ) -> Result<Sidecar, SidecarError> {
        let expected = blocks.sidecar_len();
        let found = regular(&file)?.len();
        if found != expected {
            return Err(SidecarError::Length { expected, found });
        }
        let mut name = Sha256::new();
        file.rewind().map_err(SidecarError::Read)?;
        io::copy(&mut (&file).take(expected), &mut name).map_err(SidecarError::Read)?;
        if hex(&name.finalize()) != outboard_sha256 {
            return Err(SidecarError::NameMismatch);
        }
        let outboard = PostOrderOutboard {
            root,
            tree: blocks.tree(),
            data: file,
        };
        let mut proven = ChunkNum(0);
        for range in valid_outboard_ranges(&outboard, &ChunkRanges::all()) {
            let range = range.map_err(SidecarError::Read)?;
            if range.start != proven {
                return Err(SidecarError::RootMismatch);
            }
            proven = range.end;
        }
        if proven != ChunkNum::chunks(blocks.size) {
            return Err(SidecarError::RootMismatch);
        }
        Ok(Sidecar { blocks, outboard })
    }

    /// Is block `n` of `data` the entry's? `Ok(false)` for bytes that do not hash to it, bytes not
    /// there yet and a block the file does not have. An error says nothing about the block: the disk
    /// failed, or this sidecar was cut or altered since it was proven
    /// ([`SidecarError::RootMismatch`]: no source is to blame, the sidecar is to be had again).
    pub fn check_block(&self, data: &File, n: u64) -> Result<bool, SidecarError> {
        let Some(bytes) = self.blocks.bytes(n) else {
            return Ok(false);
        };
        let block = ChunkNum::full_chunks(bytes.start)..ChunkNum::chunks(bytes.end);
        let ranges = ChunkRanges::from(block.clone());
        if holds(&block, valid_ranges(&self.outboard, data, &ranges))? {
            return Ok(true);
        }
        match holds(&block, valid_outboard_ranges(&self.outboard, &ranges))? {
            true => Ok(false),
            false => Err(SidecarError::RootMismatch),
        }
    }
}

/// Did a bao-tree check of `block` alone find it valid? Not when a file ended too early for it.
fn holds(
    block: &Range<ChunkNum>,
    valid: impl IntoIterator<Item = io::Result<Range<ChunkNum>>>,
) -> Result<bool, SidecarError> {
    match valid.into_iter().next() {
        Some(Ok(range)) => Ok(range == *block),
        None => Ok(false),
        Some(Err(e)) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
        Some(Err(e)) => Err(SidecarError::Read(e)),
    }
}

/// What one pass over a file computed: the three hashes of a catalogue entry (§5.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hashes {
    /// The file's name in the tree.
    pub sha256: String,
    /// The root its blocks and its sidecar are checked against.
    pub blake3: blake3::Hash,
    /// The sidecar's name in the tree.
    pub outboard_sha256: String,
}

/// [`hash_pass`] over a whole file another program may be writing: refused when its length is not
/// `blocks`' and when it changed before the last byte was read. The metadata is that of the file the
/// hashes speak for (its tuple, §5.5). Reads through the descriptor's own offset, from the start,
/// once the file's times have stood for 2.1 s; meanwhile `each` gets empty runs, which only ask
/// whether to go on.
///
/// Not seen, here or by the tuple: a store through a shared mapping into a page the mapping had
/// dirtied before. The kernel moves no file time for it.
pub fn hash_file(
    mut file: &File,
    blocks: Blocks,
    sidecar: impl Write,
    mut each: impl FnMut(&[u8]) -> bool,
) -> Result<(Hashes, Metadata), SidecarError> {
    let before = regular(file)?;
    if before.len() != blocks.size {
        return Err(SidecarError::Length {
            expected: blocks.size,
            found: before.len(),
        });
    }
    let since = Instant::now();
    while since.elapsed() < SETTLE {
        if !each(&[]) {
            return Err(SidecarError::Stopped);
        }
        std::thread::sleep(ASK);
    }
    // a file being written is refused here, not after gigabytes
    unchanged(file, &before)?;
    file.rewind().map_err(SidecarError::Read)?;
    let hashes = hash_pass(file, blocks, sidecar, each)?;
    unchanged(file, &before)?;
    Ok((hashes, before))
}

/// The one pass (§5.6, §7.5, §7.6): `blocks`' bytes read once from `data`, in order, for sha256,
/// BLAKE3 and the sidecar, which is written to `sidecar` as its pairs complete (two small writes a
/// block; [`io::sink`] when only the hashes are wanted) and flushed; its `fsync` is the caller's.
/// `data` must end there: one byte more is refused. `each` sees every run of bytes, at most 1 MiB,
/// once it is hashed; `false` ends the pass with [`SidecarError::Stopped`]. After any error what was
/// written to `sidecar`, and what `each` copied, is nobody's file: the caller deletes it.
pub fn hash_pass(
    data: impl Read,
    blocks: Blocks,
    sidecar: impl Write,
    each: impl FnMut(&[u8]) -> bool,
) -> Result<Hashes, SidecarError> {
    let mut data = Source {
        data,
        sha256: Sha256::new(),
        each,
        end: None,
    };
    let mut out = Out {
        out: sidecar,
        sha256: Sha256::new(),
    };
    let blake3 = match outboard_post_order(&mut data, blocks.tree(), &mut out) {
        Ok(root) => root,
        Err(e) => return Err(data.end.unwrap_or(SidecarError::Write(e))),
    };
    match io::copy(&mut data.data.by_ref().take(1), &mut io::sink()) {
        Ok(0) => {}
        Ok(_) => return Err(SidecarError::Changed),
        Err(e) => return Err(SidecarError::Read(e)),
    }
    out.flush().map_err(SidecarError::Write)?;
    Ok(Hashes {
        sha256: hex(&data.sha256.finalize()),
        blake3,
        outboard_sha256: hex(&out.sha256.finalize()),
    })
}

/// The data side of the pass: every byte bao-tree reads into its block goes through sha256 and
/// `each` on the way.
struct Source<R, F> {
    data: R,
    sha256: Sha256,
    each: F,
    /// Why there are no more bytes: with none, a failed pass failed in its writes.
    end: Option<SidecarError>,
}

impl<R: Read, F: FnMut(&[u8]) -> bool> Read for Source<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf.len().min(RUN);
        let end = match self.data.read(&mut buf[..most]) {
            Ok(0) => SidecarError::Changed,
            Ok(n) => {
                self.sha256.update(&buf[..n]);
                if (self.each)(&buf[..n]) {
                    return Ok(n);
                }
                SidecarError::Stopped
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => return Err(e),
            Err(e) => SidecarError::Read(e),
        };
        self.end = Some(end);
        // Any kind but `Interrupted`, on which `read_exact` reads on.
        Err(io::Error::other("no more data"))
    }
}

/// The sidecar side of the pass: hashed for its name as it is written.
struct Out<W> {
    out: W,
    sha256: Sha256,
}

impl<W: Write> Write for Out<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.out.write(buf)?;
        self.sha256.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

fn regular(file: &File) -> Result<Metadata, SidecarError> {
    let meta = file.metadata().map_err(SidecarError::Read)?;
    if !meta.is_file() {
        return Err(SidecarError::NotAFile);
    }
    Ok(meta)
}

fn unchanged(file: &File, before: &Metadata) -> Result<(), SidecarError> {
    match stamp(&regular(file)?) == stamp(before) {
        true => Ok(()),
        false => Err(SidecarError::Changed),
    }
}

/// What a write to a file changes: compared for equality only (no ordering decision rides a file
/// time). The ctime tells of a writer that puts the mtime back.
fn stamp(m: &Metadata) -> (u64, (i64, i64), (i64, i64)) {
    (
        m.len(),
        (m.mtime(), m.mtime_nsec()),
        (m.ctime(), m.ctime_nsec()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::hash::{sha256_bytes, sha256_file};
    use bao_tree::iter::BaoChunk;
    use blake3::hazmat::{merge_subtrees_non_root, merge_subtrees_root, HasherExt, Mode};
    use std::cell::Cell;
    use std::os::unix::fs::{symlink, FileExt};

    const MIB: u64 = 1024 * 1024;

    /// `len` bytes no two blocks of which are alike.
    fn noise(len: u64, seed: &str) -> Vec<u8> {
        let mut out = vec![0; len as usize];
        blake3::Hasher::new_derive_key(seed)
            .finalize_xof()
            .fill(&mut out);
        out
    }

    /// A dataset directory holding `data` and the sidecar the pass gave it, under its name.
    struct Fixture {
        dir: tempfile::TempDir,
        blocks: Blocks,
        hashes: Hashes,
        sidecar: Vec<u8>,
    }

    impl Fixture {
        fn new(data: &[u8], ob_log: u8) -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let blocks = Blocks::new(data.len() as u64, ob_log).unwrap();
            let mut sidecar = Vec::new();
            let hashes = hash_pass(data, blocks, &mut sidecar, |_| true).unwrap();
            std::fs::write(dir.path().join("data"), data).unwrap();
            std::fs::write(dir.path().join(&hashes.outboard_sha256), &sidecar).unwrap();
            Fixture {
                dir,
                blocks,
                hashes,
                sidecar,
            }
        }

        fn data(&self) -> File {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.dir.path().join("data"))
                .unwrap()
        }

        fn open(&self) -> Result<Sidecar, SidecarError> {
            self.open_as(&self.hashes.outboard_sha256)
        }

        fn open_as(&self, name: &str) -> Result<Sidecar, SidecarError> {
            Sidecar::open(self.dir.path(), name, self.hashes.blake3, self.blocks)
        }

        /// Hold `bytes` under their own sha256 and open them as this file's sidecar.
        fn offer(&self, bytes: &[u8]) -> Result<Sidecar, SidecarError> {
            let name = sha256_bytes(bytes);
            std::fs::write(self.dir.path().join(&name), bytes).unwrap();
            self.open_as(&name)
        }

        fn failed_blocks(&self) -> Vec<u64> {
            let (sidecar, data) = (self.open().unwrap(), self.data());
            (0..self.blocks.count())
                .filter(|&n| !sidecar.check_block(&data, n).unwrap())
                .collect()
        }
    }

    #[test]
    fn the_spec_sizes_and_the_block_size_of_a_new_sidecar() {
        // §5.2 (2)
        for (size, ob_log, len) in [
            (7_400_000_000, 14, 28_224),
            (13_000_000_000, 14, 49_536),
            (57_000_000_000, 14, 217_408),
            (111_000_000_000, 14, 423_424),
            (111_000_000_000, 12, 1_693_696),
        ] {
            let blocks = Blocks::new(size, ob_log).unwrap();
            assert_eq!(blocks.sidecar_len(), len, "{size} at {ob_log}");
            assert_eq!(blocks.tree().outboard_size(), len, "bao-tree's own");
        }
        assert_eq!(Blocks::new(57_000_000_000, 14).unwrap().count(), 3_398);
        assert_eq!(default_ob_log(LARGE_FILE), 14);
        assert_eq!(default_ob_log(LARGE_FILE - 1), 12);
    }

    #[test]
    fn the_blocks_cover_the_file_once() {
        let block = 4 * MIB;
        for (size, count) in [
            (1, 1),
            (block, 1),
            (block + 1, 2),
            (3 * block - 1, 3),
            (3 * block, 3),
        ] {
            let blocks = Blocks::new(size, 12).unwrap();
            assert_eq!(blocks.count(), count);
            let mut at = 0;
            for n in 0..count {
                let bytes = blocks.bytes(n).unwrap();
                assert_eq!(bytes.start, at);
                at = bytes.end;
            }
            assert_eq!((at, blocks.bytes(count)), (size, None));
            assert_eq!(blocks.bytes(u64::MAX), None);
        }
    }

    #[test]
    fn figures_no_node_takes_are_refused() {
        // 8 MiB is 131,072 pairs: 131,073 blocks
        let most = 131_073 * 16 * MIB;
        assert_eq!(
            Blocks::new(most, 14).unwrap().sidecar_len(),
            SIDECAR_MAX_BYTES
        );
        assert!(matches!(
            Blocks::new(most + 1, 14),
            Err(SidecarError::TooLarge(n)) if n == SIDECAR_MAX_BYTES + 64
        ));
        for ob_log in OB_LOGS {
            assert!(matches!(
                Blocks::new(u64::MAX, ob_log),
                Err(SidecarError::TooLarge(_))
            ));
        }
        for ob_log in [0, 9, 17, 53, 54, u8::MAX] {
            assert!(matches!(
                Blocks::new(MIB, ob_log),
                Err(SidecarError::BlockSize(n)) if n == ob_log
            ));
        }
        assert!(matches!(Blocks::new(0, 12), Err(SidecarError::Empty)));
    }

    #[test]
    fn the_one_pass_equals_three_separate_computations() {
        let check = |size, ob_log| {
            let data = noise(size, "pass");
            let f = Fixture::new(&data, ob_log);
            let mut separate = Vec::new();
            outboard_post_order(&data[..], f.blocks.tree(), &mut separate).unwrap();
            assert_eq!(f.hashes.sha256, sha256_bytes(&data));
            assert_eq!(f.hashes.blake3, blake3::hash(&data));
            assert_eq!(f.sidecar, separate);
            assert_eq!(f.hashes.outboard_sha256, sha256_bytes(&separate));
            assert_eq!(f.sidecar.len() as u64, f.blocks.sidecar_len());

            let mut again = Vec::new();
            let file = f.data();
            (&file).seek(io::SeekFrom::End(0)).unwrap();
            let (hashes, meta) = hash_file(&file, f.blocks, &mut again, |_| true).unwrap();
            assert_eq!((&hashes, &again), (&f.hashes, &f.sidecar));
            assert_eq!(meta.len(), size);
            assert_eq!(f.failed_blocks(), Vec::<u64>::new());
        };
        // side by side: each waits for its file's times to settle
        std::thread::scope(|s| {
            for (size, ob_log) in [
                (1, 12),
                (MIB, 10),
                (5 * MIB + 7, 10),
                (8 * MIB + 1, 12),
                (32 * MIB + 1, 14),
            ] {
                s.spawn(move || check(size, ob_log));
            }
        });
    }

    #[test]
    fn a_sidecar_of_any_other_length_is_refused() {
        for (size, ob_log, len) in [(8 * MIB + 1, 12, 128), (32 * MIB + 1, 14, 128), (9, 12, 0)] {
            let f = Fixture::new(&noise(size, "length"), ob_log);
            assert_eq!(f.sidecar.len(), len);
            let mut longer = f.sidecar.clone();
            longer.extend([0; 64]);
            let mut offers = vec![longer, [&f.sidecar[..], &[0]].concat()];
            if len > 0 {
                offers.push(f.sidecar[..len - 64].to_vec());
                offers.push(f.sidecar[..len - 1].to_vec());
                offers.push(Vec::new());
            }
            for bytes in offers {
                assert!(matches!(
                    f.offer(&bytes),
                    Err(SidecarError::Length { expected, found })
                        if (expected, found) == (len as u64, bytes.len() as u64)
                ));
            }
        }
    }

    #[test]
    fn a_swapped_or_altered_sidecar_is_refused_whatever_its_name() {
        let f = Fixture::new(&noise(5 * MIB + 7, "one"), 10);
        let other = Fixture::new(&noise(5 * MIB + 7, "two"), 10);
        assert!(f.open().is_ok());
        assert!(matches!(
            f.offer(&other.sidecar),
            Err(SidecarError::RootMismatch)
        ));
        // every hash of the outboard counts, the last block's included
        for hash in 0..f.sidecar.len() / 32 {
            let mut bytes = f.sidecar.clone();
            bytes[hash * 32] ^= 1;
            assert!(
                matches!(f.offer(&bytes), Err(SidecarError::RootMismatch)),
                "hash {hash}"
            );
        }
        // the right bytes under a wrong name, and wrong bytes under the right one
        let elsewhere = "0".repeat(64);
        std::fs::write(f.dir.path().join(&elsewhere), &f.sidecar).unwrap();
        assert!(matches!(
            f.open_as(&elsewhere),
            Err(SidecarError::NameMismatch)
        ));
        std::fs::write(f.dir.path().join(&f.hashes.outboard_sha256), &other.sidecar).unwrap();
        assert!(matches!(f.open(), Err(SidecarError::NameMismatch)));
    }

    #[test]
    fn a_name_never_leaves_the_directory() {
        let f = Fixture::new(&noise(3 * MIB, "name"), 10);
        let inside = f.dir.path().join("inside");
        std::fs::create_dir(&inside).unwrap();
        let name = f.hashes.outboard_sha256.clone();
        let open = |name: &str| Sidecar::open(&inside, name, f.hashes.blake3, f.blocks);
        for bad in [
            format!("../{name}"),
            f.dir.path().join(&name).display().to_string(),
            name.to_uppercase(),
            name[..63].to_owned(),
            format!("{name}\0"),
            String::new(),
            "..".to_owned(),
        ] {
            assert!(matches!(open(&bad), Err(SidecarError::Name)), "{bad:?}");
        }
        assert!(matches!(
            open(&name),
            Err(SidecarError::Read(e)) if e.kind() == ErrorKind::NotFound
        ));
        symlink(f.dir.path().join(&name), inside.join(&name)).unwrap();
        assert!(matches!(open(&name), Err(SidecarError::NotAFile)));
        std::fs::remove_file(inside.join(&name)).unwrap();
        std::fs::create_dir(inside.join(&name)).unwrap();
        assert!(matches!(open(&name), Err(SidecarError::NotAFile)));
        std::fs::remove_dir(inside.join(&name)).unwrap();
        // a pipe answers at once
        let pipe = std::ffi::CString::new(inside.join(&name).to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        assert!(matches!(open(&name), Err(SidecarError::NotAFile)));
    }

    #[test]
    fn a_flipped_block_fails_alone() {
        for (size, ob_log) in [(5 * MIB + 7, 10), (32 * MIB + 1, 14), (9, 12)] {
            let f = Fixture::new(&noise(size, "block"), ob_log);
            for n in 0..f.blocks.count() {
                let last = f.blocks.bytes(n).unwrap().end - 1;
                let data = f.data();
                let mut byte = [0];
                data.read_exact_at(&mut byte, last).unwrap();
                data.write_all_at(&[byte[0] ^ 1], last).unwrap();
                assert_eq!(f.failed_blocks(), [n], "{size} at {ob_log}");
                data.write_all_at(&byte, last).unwrap();
            }
            assert_eq!(f.failed_blocks(), Vec::<u64>::new());
        }
    }

    #[test]
    fn a_block_not_there_is_not_valid_and_no_error() {
        let f = Fixture::new(&noise(5 * MIB + 7, "part"), 10);
        let sidecar = f.open().unwrap();
        let data = f.data();
        data.set_len(2 * MIB + 5).unwrap();
        assert_eq!(f.failed_blocks(), [2, 3, 4, 5]);
        for n in [6, u64::MAX] {
            assert!(!sidecar.check_block(&data, n).unwrap());
        }
        // a one-block file's sidecar is empty: only the block can be at fault
        let one = Fixture::new(&noise(9, "part"), 12);
        one.data().set_len(8).unwrap();
        assert_eq!(one.failed_blocks(), [0]);
        // a disk that fails says nothing about the block
        let write_only = OpenOptions::new()
            .write(true)
            .open(f.dir.path().join("data"))
            .unwrap();
        assert!(matches!(
            sidecar.check_block(&write_only, 0),
            Err(SidecarError::Read(_))
        ));
    }

    #[test]
    fn a_sidecar_changed_after_it_was_proven_blames_no_block() {
        let f = Fixture::new(&noise(4 * MIB, "later"), 10);
        let sidecar = f.open().unwrap();
        let path = f.dir.path().join(&f.hashes.outboard_sha256);
        let held = OpenOptions::new().write(true).open(path).unwrap();
        // four blocks: the pairs of 0 and 1, of 2 and 3, then the root's
        held.write_all_at(&[0; 32], 64).unwrap();
        // a pair that still leads to the root judges its blocks
        let data = f.data();
        data.write_all_at(&[0; 32], MIB).unwrap();
        assert!(sidecar.check_block(&data, 0).unwrap());
        assert!(!sidecar.check_block(&data, 1).unwrap());
        let refused = |n| {
            matches!(
                sidecar.check_block(&data, n),
                Err(SidecarError::RootMismatch)
            )
        };
        assert!((2..4).all(refused));
        held.set_len(128).unwrap();
        assert!((0..4).all(refused));
    }

    #[test]
    fn the_caller_sees_every_byte_once_and_stops_the_pass() {
        let data = noise(9 * MIB + 3, "each");
        let f = Fixture::new(&data, 12);
        let file = f.data();
        let mut copy = Vec::new();
        let (hashes, _) = hash_file(&file, f.blocks, io::sink(), |run| {
            assert!(run.len() <= RUN);
            copy.extend_from_slice(run);
            true
        })
        .unwrap();
        assert_eq!(hashes, f.hashes);
        assert!(copy == data);

        let seen = Cell::new(0);
        let stop = hash_file(&file, f.blocks, io::sink(), |run| {
            seen.set(seen.get() + run.len());
            seen.get() < 2 * RUN
        });
        assert!(matches!(stop, Err(SidecarError::Stopped)));
        assert_eq!(seen.get(), 2 * RUN, "not one read more");

        // and before the first of them
        let stop = hash_file(&file, f.blocks, io::sink(), |run| !run.is_empty());
        assert!(matches!(stop, Err(SidecarError::Stopped)));
    }

    #[test]
    fn a_file_that_changes_under_the_pass_is_refused() {
        type Change = fn(&File, &Metadata);
        let size = 3 * MIB;
        let changes: [(&str, Change); 5] = [
            ("grown", |f, m| f.write_all_at(b"x", m.len()).unwrap()),
            ("cut", |f, m| f.set_len(m.len() - 1).unwrap()),
            ("cut to what was read", |f, _| f.set_len(MIB).unwrap()),
            ("written behind the pass", |f, _| {
                f.write_all_at(b"x", 0).unwrap()
            }),
            ("written, the mtime put back", |f, m| {
                f.write_all_at(b"x", 0).unwrap();
                f.set_modified(m.modified().unwrap()).unwrap();
            }),
        ];
        let check = |what, change: Change| {
            let f = Fixture::new(&noise(size, "change"), 10);
            let file = f.data();
            let meta = file.metadata().unwrap();
            let (since, mut runs) = (Instant::now(), 0);
            let passed = hash_file(&file, f.blocks, io::sink(), |run| {
                if run.is_empty() {
                    return true;
                }
                runs += 1;
                if runs == 1 {
                    // a file this new could be written again and keep its times (2 s on FAT)
                    let waited = since.elapsed();
                    assert!(waited > Duration::from_secs(2), "{what}: {waited:?}");
                    change(&file, &meta);
                }
                true
            });
            assert!(matches!(passed, Err(SidecarError::Changed)), "{what}");
        };
        std::thread::scope(|s| {
            for (what, change) in changes {
                s.spawn(move || check(what, change));
            }
        });
    }

    #[test]
    fn a_file_being_written_is_refused_before_it_is_read() {
        let f = Fixture::new(&noise(3 * MIB, "busy"), 10);
        let file = f.data();
        let mut read = 0;
        let passed = hash_file(&file, f.blocks, io::sink(), |run| {
            read += run.len();
            file.write_all_at(b"x", 0).unwrap();
            true
        });
        assert!(matches!(passed, Err(SidecarError::Changed)));
        assert_eq!(read, 0);
    }

    #[test]
    fn a_pass_refuses_another_length_and_anything_but_a_file() {
        let f = Fixture::new(&noise(3 * MIB, "file"), 10);
        for size in [3 * MIB - 1, 3 * MIB + 1] {
            let blocks = Blocks::new(size, 10).unwrap();
            assert!(matches!(
                hash_file(&f.data(), blocks, io::sink(), |_| panic!("no byte is read")),
                Err(SidecarError::Length { expected, found })
                    if (expected, found) == (size, 3 * MIB)
            ));
        }
        let dir = File::open(f.dir.path()).unwrap();
        assert!(matches!(
            hash_file(&dir, f.blocks, io::sink(), |_| true),
            Err(SidecarError::NotAFile)
        ));
    }

    #[test]
    fn the_failing_side_is_named() {
        /// One mebibyte, then `kind`.
        struct Fails(u64, ErrorKind);
        impl Read for Fails {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.0 >= MIB {
                    return Err(self.1.into());
                }
                let n = buf.len().min((MIB - self.0) as usize);
                self.0 += n as u64;
                Ok(n)
            }
        }
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let blocks = Blocks::new(3 * MIB, 10).unwrap();
        // also the kind a cut transfer ends with: an error, not a shorter file, nor the end of one
        for blocks in [blocks, Blocks::new(MIB, 10).unwrap()] {
            for kind in [ErrorKind::TimedOut, ErrorKind::UnexpectedEof] {
                assert!(matches!(
                    hash_pass(Fails(0, kind), blocks, io::sink(), |_| true),
                    Err(SidecarError::Read(e)) if e.kind() == kind
                ));
            }
        }
        let data = vec![0; 3 * MIB as usize];
        assert!(matches!(
            hash_pass(&data[..], blocks, Full, |_| true),
            Err(SidecarError::Write(e)) if e.kind() == ErrorKind::StorageFull
        ));
        // a writer that keeps its bytes until it is flushed
        assert!(matches!(
            hash_pass(&data[..], blocks, io::BufWriter::new(Full), |_| true),
            Err(SidecarError::Write(e)) if e.kind() == ErrorKind::StorageFull
        ));
    }

    #[test]
    fn a_source_of_any_other_length_is_refused() {
        let blocks = Blocks::new(3 * MIB, 10).unwrap();
        let data = noise(3 * MIB + 1, "source");
        for (len, ok) in [(3 * MIB - 1, false), (3 * MIB, true), (3 * MIB + 1, false)] {
            let mut seen = 0;
            let passed = hash_pass(&data[..len as usize], blocks, io::sink(), |run| {
                seen += run.len() as u64;
                true
            });
            match passed {
                Ok(_) => assert!(ok, "{len}"),
                Err(SidecarError::Changed) => assert!(!ok, "{len}"),
                Err(e) => panic!("{len}: {e}"),
            }
            assert_eq!(
                seen,
                len.min(3 * MIB),
                "no byte past the length is anyone's"
            );
        }
    }

    /// The largest sidecar a node takes, of a 2 TiB file that does not exist: block hashes made up,
    /// the pairs above them true.
    fn largest() -> (Blocks, Vec<u8>, blake3::Hash) {
        let blocks = Blocks::new(131_073 * 16 * MIB, 14).unwrap();
        let (mut out, mut stack) = (Vec::new(), Vec::new());
        for item in blocks.tree().post_order_chunks_iter() {
            let hash = match item {
                BaoChunk::Leaf { start_chunk, .. } => blake3::Hasher::new()
                    .update(&start_chunk.0.to_le_bytes())
                    .finalize_non_root(),
                BaoChunk::Parent { is_root, .. } => {
                    let (right, left) = (stack.pop().unwrap(), stack.pop().unwrap());
                    out.extend(left);
                    out.extend(right);
                    if is_root {
                        *merge_subtrees_root(&left, &right, Mode::Hash).as_bytes()
                    } else {
                        merge_subtrees_non_root(&left, &right, Mode::Hash)
                    }
                }
            };
            stack.push(hash);
        }
        (blocks, out, blake3::Hash::from(stack.pop().unwrap()))
    }

    /// This process's peak resident memory in KiB since the last call.
    fn peak_kib() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        std::fs::write("/proc/self/clear_refs", "5").unwrap();
        let line = status.lines().find(|l| l.starts_with("VmHWM")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    /// §19's memory of a dataset job, and what the 8 MiB limit costs to prove (§5.2 (2); default,
    /// measured at build). `cargo test -p node111 --lib datasets::sidecar::tests::measure -- --ignored
    /// --nocapture`; the pass's throughput needs a release binary (row P1).
    #[test]
    #[ignore = "a measurement, run by hand"]
    fn measure_the_memory_of_a_pass_and_a_check_and_the_largest_sidecar() {
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        // the first round also counts the code it pages in
        for ob_log in [10, 12, 14] {
            let path = dir.path().join("data");
            let data = File::options()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            data.set_len(64 * MIB).unwrap();
            let blocks = Blocks::new(64 * MIB, ob_log).unwrap();
            let staged = File::create(dir.path().join("sidecar")).unwrap();
            peak_kib();
            let before = peak_kib();
            let (hashes, _) = hash_file(&data, blocks, &staged, |_| true).unwrap();
            let pass = peak_kib() - before;
            let sidecar = File::open(dir.path().join("sidecar")).unwrap();
            let sidecar =
                Sidecar::prove(sidecar, &hashes.outboard_sha256, hashes.blake3, blocks).unwrap();
            peak_kib();
            let before = peak_kib();
            assert!(sidecar.check_block(&data, 0).unwrap());
            let check = peak_kib() - before;
            assert_eq!(hashes.sha256, sha256_file(&path).unwrap());
            println!("ob_log {ob_log}: a pass {pass} KiB, a block check {check} KiB");
        }
        let (blocks, bytes, root) = largest();
        assert_eq!(bytes.len() as u64, SIDECAR_MAX_BYTES);
        let name = sha256_bytes(&bytes);
        std::fs::write(dir.path().join(&name), bytes).unwrap();
        peak_kib();
        let before = peak_kib();
        let at = Instant::now();
        Sidecar::open(dir.path(), &name, root, blocks).unwrap();
        println!(
            "a sidecar of 8 MiB proven in {:?}, {} KiB",
            at.elapsed(),
            peak_kib() - before
        );
    }
}
