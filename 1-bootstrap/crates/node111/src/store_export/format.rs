//! Layer 8 row L2 (§13.1; §3 J6; L2 §8.5(i), A20; §22 D11): the export format, a node's stores
//! sealed to the node itself and signed by it.
//!
//! ```text
//! version 0x01 (1) ‖ ephemeral_pk (32) ‖ ciphertext ‖ node_sig (64)
//! ```
//!
//! - **key:** `shared = X25519(esk, own_enc_pk)` with an ephemeral fresh per export, all-zero
//!   refused; `BLAKE2b-256("111/seal/v1" ‖ shared ‖ epk ‖ rpk)` (L2 §6.4). The file holds no key:
//!   it opens only with the node's own words.
//! - **ciphertext:** Layer 5's private-object framing (`mesh111::blobs`): XChaCha20-Poly1305 per
//!   64 KiB of plaintext, nonce = chunk index (u64 LE) ‖ 16 zero bytes, AD = chunk index ‖
//!   `last_chunk`. The key is one export's, so a nonce never repeats under it.
//! - **`node_sig`:** Ed25519 by the node key over `"111/export/v1" ‖ NodeId ‖ u64 LE length ‖
//!   BLAKE3(every byte before node_sig)`.
//!
//! A store can be gigabytes: both ways hold one chunk. [`ExportReader::open`] checks the length and
//! the signature in one BLAKE3 pass before it derives a key, so nothing of a cut, altered or foreign
//! file is ever decrypted (never trust-on-decrypt, L2 §8.5). It keeps the ephemeral key that pass
//! hashed: a file swapped between the pass and the decryption fails its first chunk.

use std::ffi::OsStr;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use id111::keyset::{verify_strict_tagged, EcdhError, Keyset, KeysetError, NodeId, VerifyError};
use mesh111::blobs::{plaintext_len, AEAD_CHUNK, AEAD_CT_CHUNK, AEAD_TAG};
use zeroize::Zeroizing;

/// The format's version byte (§13.1).
pub const VERSION: u8 = 0x01;
/// The signature's domain tag (L2 §6.1, A20).
const SIGN_TAG: &[u8] = b"111/export/v1";
/// L2 §6.4 step 3's key-derivation tag.
const KEY_TAG: &[u8] = b"111/seal/v1";
/// `version ‖ ephemeral_pk`.
const HEAD: usize = 1 + 32;
/// `node_sig`.
const SIG: usize = 64;
/// How an unfinished export's name starts, beside its target.
const UNFINISHED: &str = ".111-export-";

/// Why an export was not written or not opened.
#[derive(Debug)]
pub enum ExportError {
    /// The file, the disk or the source failed.
    Io(io::Error),
    /// No ephemeral key could be drawn.
    Ephemeral(KeysetError),
    /// The key agreement refused a low-order key or an all-zero secret.
    Ecdh(EcdhError),
    /// A chunk could not be sealed, or an earlier write of this export failed.
    Seal,
    /// The file's length fits no export.
    Size(u64),
    /// The version byte is not [`VERSION`].
    Version(u8),
    /// `node_sig` does not verify under this node's key: a changed or cut file, or another node's.
    Signature(VerifyError),
    /// A chunk failed authentication.
    Decrypt,
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportError::Io(e) => write!(f, "{e}"),
            ExportError::Ephemeral(e) => write!(f, "no key for this export: {e}"),
            ExportError::Ecdh(e) => write!(f, "the export's key agreement failed: {e}"),
            ExportError::Seal => f.write_str("the export could not be sealed"),
            ExportError::Size(n) => write!(f, "not a whole export: no export is {n} bytes long"),
            ExportError::Version(v) => write!(
                f,
                "the export has format {v}; this release reads format {VERSION}"
            ),
            ExportError::Signature(e) => write!(
                f,
                "the export was changed or cut, or another node wrote it: {e}"
            ),
            ExportError::Decrypt => f.write_str("a part of the export does not decrypt"),
        }
    }
}

// No `source`: the text carries the cause, and `111` prints the whole chain.
impl std::error::Error for ExportError {}

impl From<io::Error> for ExportError {
    fn from(e: io::Error) -> Self {
        ExportError::Io(e)
    }
}

impl From<EcdhError> for ExportError {
    fn from(e: EcdhError) -> Self {
        ExportError::Ecdh(e)
    }
}

/// For the `Write` and `Read` impls, which `tar` drives.
impl From<ExportError> for io::Error {
    fn from(e: ExportError) -> Self {
        match e {
            ExportError::Io(e) => e,
            e => io::Error::new(io::ErrorKind::InvalidData, e),
        }
    }
}

/// Write one export to the new file `out`: `fill` writes the plaintext. The file is private (0600)
/// from its first byte and stands beside `out` under a temporary name until it is signed and synced,
/// so `out` is a whole export or does not exist, after an error too. An `out` that exists is refused,
/// never replaced. What a killed export left in the directory is removed first.
pub fn write_file(
    out: &Path,
    own: &Keyset,
    fill: impl FnOnce(&mut ExportWriter<'_, &File>) -> io::Result<()>,
) -> Result<(), ExportError> {
    if out.symlink_metadata().is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
    }
    if out.file_name().is_some_and(is_unfinished) {
        // The next export here would remove it.
        let e = format!("a name that starts with {UNFINISHED} is an unfinished export's");
        return Err(io::Error::new(io::ErrorKind::InvalidInput, e).into());
    }
    let dir = match out.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    // Opened first: a directory that cannot be is refused before the stores are read.
    let parent = File::open(dir)?;
    remove_unfinished(dir);
    let tmp = tempfile::Builder::new()
        .prefix(UNFINISHED)
        .tempfile_in(dir)?;
    // Held while this process writes, so `remove_unfinished` can tell. A filesystem without locks
    // refuses that one's too, and nothing is removed there.
    let _ = lock(tmp.as_file());
    let mut w = ExportWriter::new(tmp.as_file(), own)?;
    fill(&mut w)?;
    w.finish()?.sync_all()?;
    place(tmp, out, || parent.sync_all())?;
    Ok(())
}

/// Give the signed and synced file its name, and sync the directory that holds it. When that fails
/// the name may not outlive a power cut: the export is taken back, so a retry finds `out` free.
fn place(
    tmp: tempfile::NamedTempFile,
    out: &Path,
    sync_dir: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    tmp.persist_noclobber(out).map_err(|e| e.error)?;
    match sync_dir() {
        // A filesystem that syncs no directories (fsync(2); some network mounts): none is owed.
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP)) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(out);
            Err(e)
        }
        Ok(()) => Ok(()),
    }
}

fn is_unfinished(name: &OsStr) -> bool {
    name.as_bytes().starts_with(UNFINISHED.as_bytes())
}

/// Remove the unfinished exports in `dir` whose writer died (Ctrl-C, a power cut): each can be as
/// large as the stores, and `ls` does not show it. One still being written is locked. Best effort.
fn remove_unfinished(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if !is_unfinished(&entry.file_name()) {
            continue;
        }
        // A planted link is not followed, a pipe not waited on.
        let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(entry.path())
        else {
            continue;
        };
        // An empty one may be another export's that is about to lock it; it takes no space.
        let written = file.metadata().is_ok_and(|m| m.is_file() && m.len() > 0);
        if written && lock(&file).is_ok() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// An exclusive `flock` without waiting; it dies with the descriptor.
fn lock(file: &File) -> io::Result<()> {
    // SAFETY: `file` owns a valid open descriptor for this call's duration.
    match unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Seals the plaintext written to it into `W`, one chunk at a time (§13.1). Only
/// [`ExportWriter::finish`] seals the last chunk and signs: without it the bytes are no export.
pub struct ExportWriter<'k, W: Write> {
    out: W,
    own: &'k Keyset,
    key: ChunkKey,
    /// Every byte before `node_sig`, hashed and counted.
    hash: blake3::Hasher,
    len: u64,
    index: u64,
    /// The open chunk's plaintext: sealed once more follows, or by `finish`.
    chunk: Zeroizing<Vec<u8>>,
    /// A chunk was lost to a failed write: this export can no longer be finished.
    broken: bool,
}

impl<'k, W: Write> ExportWriter<'k, W> {
    /// Start an export of the node `own`, sealed to its own key under a fresh ephemeral.
    pub fn new(out: W, own: &'k Keyset) -> Result<Self, ExportError> {
        // A keyset of random halves: only its X25519 one is used.
        let mut halves = Zeroizing::new([0u8; 64]);
        getrandom::getrandom(&mut halves[..])
            .map_err(|e| ExportError::Ephemeral(KeysetError::Entropy(e)))?;
        let ephemeral = Keyset::from_bytes(&halves).map_err(ExportError::Ephemeral)?;
        Self::with_ephemeral(out, own, &ephemeral)
    }

    fn with_ephemeral(out: W, own: &'k Keyset, ephemeral: &Keyset) -> Result<Self, ExportError> {
        let (epk, rpk) = (ephemeral.x25519_public(), own.x25519_public());
        let mut w = ExportWriter {
            out,
            own,
            key: ChunkKey::derive(&*ephemeral.ecdh(&rpk)?, &epk, &rpk),
            hash: blake3::Hasher::new(),
            len: 0,
            index: 0,
            chunk: Zeroizing::new(Vec::with_capacity(AEAD_CT_CHUNK)),
            broken: false,
        };
        w.put(&[VERSION])?;
        w.put(&epk)?;
        Ok(w)
    }

    /// Seal the last chunk, sign, and hand `W` back flushed.
    pub fn finish(mut self) -> Result<W, ExportError> {
        self.seal(true)?;
        let signed = signed_bytes(&self.own.node_id(), self.len, &self.hash.finalize());
        self.out
            .write_all(&self.own.sign_with_tag(SIGN_TAG, &signed))?;
        self.out.flush()?;
        Ok(self.out)
    }

    /// Seal the open chunk and write it. A failure is final: sealing again under this index would
    /// reuse its nonce, and skipping it would sign a file with a hole.
    fn seal(&mut self, last: bool) -> Result<(), ExportError> {
        if std::mem::replace(&mut self.broken, true) {
            return Err(ExportError::Seal);
        }
        self.key.seal(self.index, last, &mut self.chunk)?;
        let sealed = std::mem::take(&mut *self.chunk);
        let written = self.put(&sealed);
        *self.chunk = sealed;
        self.chunk.clear();
        written?;
        self.index += 1;
        self.broken = false;
        Ok(())
    }

    /// Bytes before `node_sig`: written, hashed and counted.
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.hash.update(bytes);
        self.len += bytes.len() as u64;
        Ok(())
    }
}

impl<W: Write> Write for ExportWriter<'_, W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        // Full, and more follows: this chunk is not the last.
        if self.chunk.len() == AEAD_CHUNK {
            self.seal(false)?;
        }
        let n = data.len().min(AEAD_CHUNK - self.chunk.len());
        self.chunk.extend_from_slice(&data[..n]);
        Ok(n)
    }

    /// The open chunk stays: whether it is the last one is not known yet.
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Reads one export's plaintext, one chunk at a time (§13.1). It exists only for a file whose
/// signature verified.
pub struct ExportReader<R: Read> {
    src: R,
    key: ChunkKey,
    /// Ciphertext bytes not read yet.
    left: u64,
    index: u64,
    /// The open chunk; its plaintext not handed out yet is `chunk[at..end]`.
    chunk: Zeroizing<Vec<u8>>,
    at: usize,
    end: usize,
}

impl<R: Read> fmt::Debug for ExportReader<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExportReader(..)")
    }
}

impl<R: Read + Seek> ExportReader<R> {
    /// Open an export of the node `own` (§13.1): its length, its version, then its signature over
    /// one BLAKE3 pass; only then the key.
    pub fn open(mut src: R, own: &Keyset) -> Result<Self, ExportError> {
        let size = src.seek(SeekFrom::End(0))?;
        let left = size.saturating_sub((HEAD + SIG) as u64);
        plaintext_len(left).map_err(|_| ExportError::Size(size))?;
        src.seek(SeekFrom::Start(0))?;

        let mut head = [0u8; HEAD];
        src.read_exact(&mut head)?;
        if head[0] != VERSION {
            return Err(ExportError::Version(head[0]));
        }
        let mut hash = blake3::Hasher::new();
        hash.update(&head);
        let mut chunk = Zeroizing::new(vec![0u8; AEAD_CT_CHUNK]);
        let mut unread = left;
        while unread > 0 {
            let part = next_len(unread);
            src.read_exact(&mut chunk[..part])?;
            hash.update(&chunk[..part]);
            unread -= part as u64;
        }
        let mut sig = [0u8; SIG];
        src.read_exact(&mut sig)?;
        let signed = signed_bytes(&own.node_id(), HEAD as u64 + left, &hash.finalize());
        verify_strict_tagged(&own.node_id(), SIGN_TAG, &signed, &sig)
            .map_err(ExportError::Signature)?;

        let [_, epk @ ..] = head;
        let key = ChunkKey::derive(&*own.ecdh(&epk)?, &epk, &own.x25519_public());
        src.seek(SeekFrom::Start(HEAD as u64))?;
        Ok(ExportReader {
            src,
            key,
            left,
            index: 0,
            chunk,
            at: 0,
            end: 0,
        })
    }
}

impl<R: Read> Read for ExportReader<R> {
    /// The end of the export is `Ok(0)`; a chunk that fails is an error at every later call too,
    /// never a short export.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at == self.end && self.left > 0 {
            let part = next_len(self.left);
            let last = part as u64 == self.left;
            self.src.read_exact(&mut self.chunk[..part])?;
            let plain = self
                .key
                .open(self.index, last, &mut self.chunk[..part])
                .ok_or(ExportError::Decrypt)?;
            self.left -= part as u64;
            self.index += 1;
            (self.at, self.end) = (0, plain);
        }
        let n = out.len().min(self.end - self.at);
        out[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// The next sealed chunk's length with `left` ciphertext bytes to go.
fn next_len(left: u64) -> usize {
    left.min(AEAD_CT_CHUNK as u64) as usize
}

/// What `node_sig` covers after its tag (§13.1): `NodeId ‖ u64 LE length ‖ BLAKE3`.
fn signed_bytes(node: &NodeId, len: u64, hash: &blake3::Hash) -> [u8; 72] {
    let mut out = [0u8; 72];
    out[..32].copy_from_slice(node.as_bytes());
    out[32..40].copy_from_slice(&len.to_le_bytes());
    out[40..].copy_from_slice(hash.as_bytes());
    out
}

/// One export's key and its XChaCha20-Poly1305 (§13.1). This crate has no direct edge on
/// `chacha20poly1305`, which `mesh111` links, so the cipher is composed as draft-irtf-cfrg-xchacha-03
/// §2.3 defines it: HChaCha20 makes the chunk's subkey, and ring's ChaCha20-Poly1305 (rustls's, its
/// packet cipher takes any associated data) runs under it. The tests hold it to `mesh111`'s own.
struct ChunkKey(Zeroizing<[u8; 32]>);

impl ChunkKey {
    /// L2 §6.4 step 3: `BLAKE2b-256("111/seal/v1" ‖ shared ‖ epk ‖ rpk)`.
    fn derive(shared: &[u8; 32], epk: &[u8; 32], rpk: &[u8; 32]) -> ChunkKey {
        use blake2::digest::{consts::U32, Digest, Output};
        let mut h = blake2::Blake2b::<U32>::new();
        for part in [KEY_TAG, shared, epk, rpk] {
            Digest::update(&mut h, part);
        }
        let mut key = Zeroizing::new([0u8; 32]);
        let out: &mut Output<blake2::Blake2b<U32>> = (&mut *key).into();
        h.finalize_into(out);
        ChunkKey(key)
    }

    /// Seal `chunk` in place and append its tag.
    fn seal(&self, index: u64, last: bool, chunk: &mut Vec<u8>) -> Result<(), ExportError> {
        let tag = self
            .cipher(index)
            .and_then(|c| c.encrypt_in_place(0, &associated(index, last), chunk).ok())
            .ok_or(ExportError::Seal)?;
        chunk.extend_from_slice(tag.as_ref());
        Ok(())
    }

    /// Open `chunk` in place: its plaintext's length, or `None` when it does not authenticate.
    fn open(&self, index: u64, last: bool, chunk: &mut [u8]) -> Option<usize> {
        let plain = chunk.len().checked_sub(AEAD_TAG)?;
        self.cipher(index)?
            .decrypt_in_place(0, &associated(index, last), chunk)
            .ok()?;
        Some(plain)
    }

    /// The chunk's ChaCha20-Poly1305. Its nonce is the 24-byte one's last 8 bytes, which are zero,
    /// and one subkey seals one chunk.
    fn cipher(&self, index: u64) -> Option<Box<dyn rustls::quic::PacketKey>> {
        use rustls::crypto::cipher::{AeadKey, Iv};
        let mut nonce = [0u8; 16];
        nonce[..8].copy_from_slice(&index.to_le_bytes());
        let subkey = hchacha20(&self.0, &nonce);
        let suite = rustls::crypto::ring::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256.tls13()?;
        Some(
            suite
                .quic?
                .packet_key(AeadKey::from(*subkey), Iv::from([0u8; 12])),
        )
    }
}

/// A chunk's associated data (§13.1): its index (u64 LE) ‖ `last_chunk`.
fn associated(index: u64, last: bool) -> [u8; 9] {
    let mut ad = [0u8; 9];
    ad[..8].copy_from_slice(&index.to_le_bytes());
    ad[8] = u8::from(last);
    ad
}

/// HChaCha20 (draft-irtf-cfrg-xchacha-03 §2.2).
fn hchacha20(key: &[u8; 32], nonce: &[u8; 16]) -> Zeroizing<[u8; 32]> {
    fn quarter(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(16);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(12);
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(8);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(7);
    }
    let mut s = Zeroizing::new([0u32; 16]);
    let words = [b"expand 32-byte k".as_slice(), key, nonce];
    for (word, bytes) in s
        .iter_mut()
        .zip(words.iter().flat_map(|p| p.as_chunks::<4>().0))
    {
        *word = u32::from_le_bytes(*bytes);
    }
    for _ in 0..10 {
        quarter(&mut s, 0, 4, 8, 12);
        quarter(&mut s, 1, 5, 9, 13);
        quarter(&mut s, 2, 6, 10, 14);
        quarter(&mut s, 3, 7, 11, 15);
        quarter(&mut s, 0, 5, 10, 15);
        quarter(&mut s, 1, 6, 11, 12);
        quarter(&mut s, 2, 7, 8, 13);
        quarter(&mut s, 3, 4, 9, 14);
    }
    let mut out = Zeroizing::new([0u8; 32]);
    let ends = s[..4].iter().chain(&s[12..]);
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(ends) {
        *bytes = word.to_le_bytes();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh111::blobs::{decrypt_object, ObjectKey};
    use sha2::{Digest, Sha256};
    use std::cell::Cell;
    use std::io::Cursor;
    use std::os::unix::fs::PermissionsExt;
    use std::rc::Rc;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    fn keys(sign_seed: &str, scalar: &str) -> Keyset {
        Keyset::from_bytes(&hex(&format!("{sign_seed}{scalar}")).try_into().unwrap()).unwrap()
    }

    /// RFC 8032 §7.1 test 1's seed and RFC 7748 §6.1's Alice.
    fn node() -> Keyset {
        keys(
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        )
    }

    /// RFC 8032 §7.1 test 2's seed and RFC 7748 §6.1's Bob: another node, and the vectors' ephemeral.
    fn other() -> Keyset {
        keys(
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb",
        )
    }

    fn plain(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    /// `data` as an export of [`node`] under the vectors' ephemeral, written in uneven pieces.
    fn export(data: &[u8]) -> Vec<u8> {
        let node = node();
        let mut w = ExportWriter::with_ephemeral(Vec::new(), &node, &other()).unwrap();
        for piece in data.chunks(50_001) {
            w.write_all(piece).unwrap();
        }
        w.finish().unwrap()
    }

    fn open(file: &[u8]) -> Result<ExportReader<Cursor<&[u8]>>, ExportError> {
        ExportReader::open(Cursor::new(file), &node())
    }

    fn read(file: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        open(file)?.read_to_end(&mut out)?;
        Ok(out)
    }

    /// `body`, the bytes before `node_sig`, with a good signature of `signer`.
    fn signed(body: &[u8], signer: &Keyset) -> Vec<u8> {
        let bytes = signed_bytes(&signer.node_id(), body.len() as u64, &blake3::hash(body));
        [body, &signer.sign_with_tag(SIGN_TAG, &bytes)].concat()
    }

    /// The bytes, from an implementation that shares no code with this one (Python: the
    /// `cryptography` package's X25519, Ed25519, ChaCha20 and ChaCha20-Poly1305, `hashlib`'s
    /// BLAKE2b, a BLAKE3 written from its paper): one short export whole, and the SHA-256 of an
    /// empty one and of one with two full chunks and 5 bytes.
    #[test]
    fn a_fixed_key_vector() {
        let short = export(b"111 store export");
        let want = "01de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4fa8b80b70ca\
                    592c03f15aa6ca58c56367194738d936f68954bb3c0526228e1f3113153b0171e2fefd03ff37\
                    0c515f34fbcc43f844317b4ccc0ef204debc5c0006d9be20fd706a0a1c0a8f245f5d9712437c\
                    a8a6d51a104250dafba22cb756af0e";
        assert_eq!(short, hex(want));
        for (len, sum) in [
            (
                0,
                "3da112754dfd1bb5e6130a716386d01ca2afa78cbe95b31098f1bf4ad940d0d3",
            ),
            (
                2 * AEAD_CHUNK + 5,
                "c756d72d690e0795a3e07b1660b73fe9866ea71f6e86832e1395e911d39432d9",
            ),
        ] {
            let file = export(&plain(len));
            assert_eq!(Sha256::digest(&file)[..], hex(sum), "{len} bytes");
        }
    }

    /// draft-irtf-cfrg-xchacha-03 §2.2.1.
    #[test]
    fn hchacha20_known_answer() {
        let key: [u8; 32] = std::array::from_fn(|i| i as u8);
        let nonce = hex("000000090000004a0000000031415927").try_into().unwrap();
        let want = "82413b4227b27bfed30e42508a877d73a0f9e4d58a74a853c12ec41326d3ecdc";
        assert_eq!(hchacha20(&key, &nonce)[..], hex(want));
    }

    /// Every length around a chunk's edge comes back whole, and the ciphertext is Layer 5's private
    /// object, byte for byte: `mesh111` opens it under the same key.
    #[test]
    fn a_round_trip_in_layer_5s_framing() {
        let key = ChunkKey::derive(
            &node().ecdh(&other().x25519_public()).unwrap(),
            &other().x25519_public(),
            &node().x25519_public(),
        );
        let key = ObjectKey::from_bytes(*key.0);
        for len in [
            0,
            1,
            AEAD_CHUNK - 1,
            AEAD_CHUNK,
            AEAD_CHUNK + 1,
            3 * AEAD_CHUNK,
        ] {
            let data = plain(len);
            let file = export(&data);
            assert_eq!(read(&file).unwrap(), data, "{len} bytes");
            let sealed = &file[HEAD..file.len() - SIG];
            assert_eq!(*decrypt_object(&key, sealed).unwrap(), data, "{len} bytes");
        }
    }

    /// A fresh ephemeral per export: the same stores never seal to the same bytes twice, and both
    /// open.
    #[test]
    fn every_export_has_its_own_key() {
        let node = node();
        let [a, b] = [(); 2].map(|()| {
            let mut w = ExportWriter::new(Vec::new(), &node).unwrap();
            w.write_all(b"the same").unwrap();
            w.finish().unwrap()
        });
        assert_ne!(a[1..HEAD], b[1..HEAD]);
        assert_ne!(a[HEAD..HEAD + 8], b[HEAD..HEAD + 8]);
        assert_eq!(read(&a).unwrap(), b"the same");
        assert_eq!(read(&b).unwrap(), b"the same");
    }

    /// One flipped byte anywhere is refused by the signature (the version byte by its own check):
    /// no key is derived and nothing is decrypted, as the errors of those steps never show.
    #[test]
    fn one_flipped_byte_is_refused_before_any_decryption() {
        let good = export(b"111 store export");
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x01;
            match open(&bad).unwrap_err() {
                ExportError::Version(0x00) if i == 0 => {}
                ExportError::Signature(_) if i > 0 => {}
                e => panic!("byte {i}: {e:?}"),
            }
        }
        // The same past the first chunk, in a file of three.
        let mut bad = export(&plain(3 * AEAD_CHUNK));
        bad[HEAD + 2 * AEAD_CT_CHUNK + 7] ^= 0x80;
        assert!(matches!(open(&bad), Err(ExportError::Signature(_))));
    }

    /// A cut at a chunk boundary, or any other, is refused before decryption; so is a longer file.
    /// Even under a good signature a cut or reordered ciphertext does not decrypt.
    #[test]
    fn a_truncation_at_a_chunk_boundary_is_refused() {
        let good = export(&plain(3 * AEAD_CHUNK));
        let body = &good[..good.len() - SIG];
        let two = HEAD + 2 * AEAD_CT_CHUNK;
        for cut in [&good[..two], &good[..two + SIG], &good[..good.len() - 1]] {
            let e = open(cut).unwrap_err();
            assert!(matches!(e, ExportError::Signature(_)), "{e:?}");
        }
        let kept_sig = [&good[..two], &good[good.len() - SIG..]].concat();
        assert!(matches!(open(&kept_sig), Err(ExportError::Signature(_))));
        let longer = [&good[..], &[0u8; 100]].concat();
        assert!(matches!(open(&longer), Err(ExportError::Signature(_))));

        let mut out = Vec::new();
        let cut = signed(&body[..two], &node());
        let mut r = open(&cut).unwrap();
        let e = r.read_to_end(&mut out).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(r.read(&mut [0u8]).is_err(), "never a short export");
        assert_eq!(
            out,
            plain(AEAD_CHUNK),
            "the last chunk kept was not sealed as the last"
        );
        let (first, second) = body[HEAD..two].split_at(AEAD_CT_CHUNK);
        let swapped = [&body[..HEAD], second, first, &body[two..]].concat();
        assert!(read(&signed(&swapped, &node())).is_err());
    }

    /// A length no export has is refused before a byte is read.
    #[test]
    fn a_length_that_fits_no_export_is_refused_first() {
        struct Sized(u64);
        impl Read for Sized {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("read before the length was checked")
            }
        }
        impl Seek for Sized {
            fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
                assert_eq!(to, SeekFrom::End(0));
                Ok(self.0)
            }
        }
        let one = (HEAD + SIG + AEAD_CT_CHUNK) as u64;
        for len in [
            0,
            1,
            (HEAD + SIG) as u64,
            (HEAD + SIG + 15) as u64,
            one + 1,
            one + 16,
        ] {
            let e = ExportReader::open(Sized(len), &node()).unwrap_err();
            assert!(
                matches!(e, ExportError::Size(n) if n == len),
                "{len}: {e:?}"
            );
        }
    }

    /// Another node's export is refused, and so is one sealed to this node by somebody else: anyone
    /// can do that with the public key, so only the signature says whose it is (L2 §8.5).
    #[test]
    fn an_export_of_another_node_is_refused() {
        let theirs = {
            let other = other();
            let w = ExportWriter::new(Vec::new(), &other).unwrap();
            w.finish().unwrap()
        };
        assert!(matches!(open(&theirs), Err(ExportError::Signature(_))));
        let mine = export(b"planted");
        let planted = signed(&mine[..mine.len() - SIG], &other());
        assert!(matches!(open(&planted), Err(ExportError::Signature(_))));
    }

    /// The signature counts for the bytes it was checked on: a file replaced right after the pass by
    /// one anybody can seal to this node does not decrypt.
    #[test]
    fn a_file_swapped_after_the_check_does_not_decrypt() {
        struct Swapping {
            file: Cursor<Vec<u8>>,
            next: Vec<u8>,
            rewinds: u8,
        }
        impl Read for Swapping {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.file.read(buf)
            }
        }
        impl Seek for Swapping {
            fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
                self.rewinds += u8::from(matches!(to, SeekFrom::Start(_)));
                if self.rewinds == 2 {
                    std::mem::swap(self.file.get_mut(), &mut self.next);
                }
                self.file.seek(to)
            }
        }
        let node = node();
        let mut w = ExportWriter::new(Vec::new(), &node).unwrap();
        w.write_all(b"other stores.").unwrap();
        let src = Swapping {
            file: Cursor::new(export(b"my own stores")),
            next: w.finish().unwrap(),
            rewinds: 0,
        };
        let mut r = ExportReader::open(src, &node).unwrap();
        let mut out = Vec::new();
        assert!(r.read_to_end(&mut out).is_err());
        assert_eq!(r.src.rewinds, 2, "swapped");
        assert!(out.is_empty());
    }

    /// Both ways hold one chunk, whatever the size: no buffer grows, no single read or write is
    /// longer than a sealed chunk, and the bytes in and out never drift further apart than one.
    #[test]
    fn memory_is_bounded_by_one_chunk() {
        const LEN: usize = 40 * AEAD_CHUNK + 123;
        struct Meter<T>(T, Rc<Cell<usize>>);
        impl<T> Meter<T> {
            fn count(&self, n: usize) {
                assert!(n <= AEAD_CT_CHUNK, "{n} bytes in one call");
                self.1.set(self.1.get() + n);
            }
        }
        impl<T: Write> Write for Meter<T> {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.count(b.len());
                self.0.write(b)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl<T: Read> Read for Meter<T> {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.count(b.len());
                self.0.read(b)
            }
        }
        impl<T: Seek> Seek for Meter<T> {
            fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
                self.0.seek(to)
            }
        }
        let (node, data, moved) = (node(), plain(LEN), Rc::new(Cell::new(0)));
        let mut w = ExportWriter::new(Meter(Vec::new(), moved.clone()), &node).unwrap();
        let held = w.chunk.capacity();
        for (i, piece) in data.chunks(9_973).enumerate() {
            w.write_all(piece).unwrap();
            let taken = (i + 1) * 9_973;
            assert!(moved.get() + AEAD_CT_CHUNK >= taken.min(LEN), "held back");
        }
        assert_eq!(w.chunk.capacity(), held);
        let file = w.finish().unwrap().0;

        let mut r = ExportReader::open(Meter(Cursor::new(file), moved.clone()), &node).unwrap();
        assert!(r.chunk.len() == AEAD_CT_CHUNK && r.chunk.capacity() == AEAD_CT_CHUNK);
        moved.set(0);
        let (mut got, mut piece) = (0, [0u8; 9_973]);
        loop {
            let n = r.read(&mut piece).unwrap();
            if n == 0 {
                break;
            }
            assert_eq!(piece[..n], data[got..got + n]);
            got += n;
            assert!(
                moved.get() <= (got / AEAD_CHUNK + 1) * AEAD_CT_CHUNK,
                "read ahead"
            );
        }
        assert_eq!(got, LEN);
        assert_eq!(r.chunk.capacity(), AEAD_CT_CHUNK);
    }

    /// A write that failed ends the export: retrying cannot reuse the chunk's nonce, and `finish`
    /// cannot sign a file with a hole.
    #[test]
    fn a_failed_write_can_never_be_finished() {
        struct Full(Rc<Cell<bool>>, Vec<u8>);
        impl Write for Full {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                if self.0.get() {
                    return Err(io::ErrorKind::StorageFull.into());
                }
                self.1.write(b)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (node, full) = (node(), Rc::new(Cell::new(false)));
        let mut w = ExportWriter::new(Full(full.clone(), Vec::new()), &node).unwrap();
        w.write_all(&plain(AEAD_CHUNK)).unwrap();
        full.set(true);
        let e = w.write_all(b"more").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::StorageFull);
        full.set(false);
        w.write_all(b"more").unwrap();
        assert!(matches!(w.finish(), Err(ExportError::Seal)));
    }

    /// The file is 0600 from its first byte and has its name only once it is whole; a failed export
    /// leaves nothing, and what already has the name is never replaced.
    #[test]
    fn the_file_is_private_and_whole_or_absent() {
        let t = tempfile::tempdir().unwrap();
        let (node, out) = (node(), t.path().join("node.111"));
        let names = || std::fs::read_dir(t.path()).unwrap().count();
        write_file(&out, &node, |w| {
            assert!(!out.exists() && names() == 1);
            let beside = std::fs::read_dir(t.path())?.next().unwrap()?.metadata()?;
            assert_eq!(beside.len(), HEAD as u64, "the head is out");
            assert_eq!(beside.permissions().mode() & 0o7777, 0o600);
            w.write_all(b"the stores")
        })
        .unwrap();
        assert_eq!(names(), 1);
        assert_eq!(out.metadata().unwrap().permissions().mode() & 0o7777, 0o600);
        let file = std::fs::read(&out).unwrap();
        assert_eq!(read(&file).unwrap(), b"the stores");

        let link = t.path().join("link");
        std::os::unix::fs::symlink(t.path().join("nowhere"), &link).unwrap();
        for taken in [&out, &link] {
            let e = write_file(taken, &node, |_| panic!("refused first")).unwrap_err();
            assert!(matches!(&e, ExportError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists));
        }
        assert_eq!(std::fs::read(&out).unwrap(), file);

        let failed = t.path().join("failed.111");
        let e = write_file(&failed, &node, |w| {
            w.write_all(b"half")?;
            Err(io::ErrorKind::StorageFull.into())
        });
        assert!(e.is_err());
        let raced = write_file(&failed, &node, |w| {
            std::fs::write(&failed, b"another file")?;
            w.write_all(b"the stores")
        });
        assert!(raced.is_err());
        assert_eq!(std::fs::read(&failed).unwrap(), b"another file");
        assert_eq!(names(), 3, "no temporary file stays");
    }

    /// A killed export (Ctrl-C, a power cut) removes nothing itself: the next one into the directory
    /// takes its unfinished file away, never one still being written or what only looks like one.
    #[test]
    fn the_next_export_removes_what_a_killed_one_left() {
        let t = tempfile::tempdir().unwrap();
        let (node, at) = (node(), |name: &str| t.path().join(name));
        let left = at(".111-export-killed");
        let e = write_file(&at("killed.111"), &node, |w| {
            w.write_all(b"half")?;
            // A second name for the file being written stays behind, as the first would at a kill.
            let live = std::fs::read_dir(t.path())?.next().unwrap()?.path();
            std::fs::hard_link(&live, &left)?;
            write_file(&at("beside.111"), &node, |w| w.write_all(b"the stores")).unwrap();
            assert!(live.exists() && left.exists(), "still being written");
            Err(io::ErrorKind::Interrupted.into())
        });
        assert!(e.is_err() && left.exists());

        std::fs::write(at("111-export-notes"), b"mine").unwrap();
        std::fs::write(at(".111-export-new"), b"").unwrap();
        std::fs::create_dir(at(".111-export-dir")).unwrap();
        std::os::unix::fs::symlink(at("beside.111"), at(".111-export-link")).unwrap();
        write_file(&at("next.111"), &node, |w| w.write_all(b"the stores")).unwrap();
        let mut names: Vec<_> = std::fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        let kept = [
            ".111-export-dir",
            ".111-export-link",
            ".111-export-new",
            "111-export-notes",
            "beside.111",
            "next.111",
        ];
        assert_eq!(names, kept);

        // So no export may be given such a name.
        let e = write_file(&at(".111-export-mine"), &node, |_| panic!("refused first"));
        assert!(matches!(e, Err(ExportError::Io(e)) if e.kind() == io::ErrorKind::InvalidInput));
    }

    /// An error means that `out` does not exist, the last step's too: a retry is not refused by an
    /// export its user was told had failed. A filesystem that syncs no directories is no failure.
    #[test]
    fn a_directory_that_fails_to_sync_leaves_no_export() {
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("node.111");
        for (errno, placed) in [(libc::EIO, false), (libc::EINVAL, true)] {
            let tmp = tempfile::NamedTempFile::new_in(t.path()).unwrap();
            let done = place(tmp, &out, || Err(io::Error::from_raw_os_error(errno)));
            assert_eq!((done.is_ok(), out.exists()), (placed, placed), "{errno}");
        }
    }
}
