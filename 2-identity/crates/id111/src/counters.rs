//! §6.5 — replay protection: counters, not clocks (plus §6.2's announce
//! counter and §8.4's restore semantics).
//!
//! Implements (owner: T4): per-peer persistent 64-bit counters carried in
//! AEAD associated data (§6.4) + a 32-entry sliding acceptance window. No
//! wall-clock anywhere (§12 rule 15).
//!
//! Commit discipline: receive windows and per-peer send counters are
//! batch-committed every N packets and on clean shutdown (the §6.2 announce
//! counter instead commits synchronously — fsync — BEFORE the announce it
//! authorizes is transmitted; announces are rare, and the flash-wear argument
//! never applies to them — panel seams#1). After an unclean reboot BOTH sides
//! apply a conservative forward jump with **J ≥ N** (send-side counter and
//! receive-side high-water alike); the receive side accepts the resulting gap
//! harmlessly — a jump only advances the window — for `on_receive`, while
//! `observe_counter` judges the gap from the persisted high-water (A12
//! below). The §6.5 residual is stated honestly: a receiver's stale-by-≤N
//! persisted window can re-accept already-consumed frames after an unclean
//! reboot; content-level idempotency is Layer 5's (§13).
//!
//! Unclean-vs-clean detection: the `counters` file carries a clean-shutdown
//! flag byte. On disk the file is ALWAYS marked dirty/running except by
//! [`CounterStore::shutdown`]; [`CounterStore::open`] treats any flag it does
//! not know as an unclean previous run and applies the jump (fail-safe: a torn
//! flag byte costs only a harmless forward jump). 0x01 is a clean stop, 0x02
//! an orderly stop with A12 floors live (below).
//!
//! Restore (§8.4): state present ⇒ reuse as-is (`open`). State absent ⇒
//! [`CounterStore::restore_pending`]: the node MUST NOT announce
//! ([`CounterStore::next_announce_counter`] errors) until
//! [`CounterStore::set_restore_floor`] sets `counter = floor + 1024` — the
//! floor learned from mesh-gossiped copies of its own prior announces, else
//! operator-supplied, else 0 only for a never-before-deployed identity — and
//! applies the same jump to per-peer traffic send-counters on new sessions.
//! Until the floor is set **nothing is written** to the `counters` file:
//! [`CounterStore::shutdown`], [`CounterStore::commit`] and the batch commit
//! refuse with [`CounterError::RestoreFloorRequired`]. A file written in that
//! state would carry `announce_last = 0` and read as *state present* at the
//! next open — the floor silently replaced by a counter reset (Layer 5
//! Wave 2 hardening; `os/2-identity/README.md` §13.1, A3 note).
//!
//! Layer 5 amendments (`os/5-messaging/README.md` §4, §19):
//!
//! - **A11 — verdict, not rejection.** [`CounterStore::observe_counter`]
//!   offers a verified packet's counter to the same 32-entry window as
//!   [`CounterStore::on_receive`], advancing it exactly as `on_receive` would
//!   for an accepted counter, but reports a counter the window would reject
//!   as [`Freshness::Stale`] (no state change) instead of an error. For
//!   `msg_seq` kinds replay authority is Layer 5's own receive state; the
//!   verdict only gates connection attribution, card answers and proactive
//!   pushes (L5 §4, §8.1). `on_receive` keeps the §6.5 rejecting contract.
//! - **A12 — the unclean-reboot verdict (L5 integrated review M1).** The
//!   jump leaves a gap between a persisted peer's high-water as persisted
//!   and the jumped window's trailing edge (J = N = 64 ⇒ the window takes
//!   only `(persisted + 32, persisted + 64]`), and a live peer that was not
//!   restarted sends its next counters into that gap: without A12 each one
//!   is `Stale` and L5 attributes nothing from that peer for up to 32
//!   packets. So an unclean [`CounterStore::open`] records each persisted
//!   peer's window as its **unclean floor**. [`CounterStore::observe_counter`]
//!   judges a counter that falls behind the jumped window against it: at or
//!   below the persisted high-water ⇒ `Stale`; above it ⇒ offered to the
//!   floor window — a §6.5 window on the un-jumped timeline that every
//!   counter accepted since the open also enters — unseen ⇒ `Fresh`,
//!   recorded there (a second observation is `Stale`); seen, or 32 or more
//!   behind the highest counter accepted since the open ⇒ `Stale`. The floor
//!   survives batch commits and is dropped once the peer's counters reach the
//!   jumped high-water (the two windows then agree). Residual: one of the
//!   last ≤ N pre-crash packets, replayed after the crash, can attribute a
//!   socket for pushes of sealed items it cannot read and for card answers —
//!   the bounded residual §6.5 already hands to Layer 5 idempotency (A11).
//!   `on_receive` and the send side keep the jump unchanged.
//! - **A12, repeated restarts (note of 2026-12-24).** The jump of the receive
//!   side is never written: while a floor is live the file holds that peer's
//!   un-jumped window, so any number of cuts is one jump from the real
//!   high-water (written, each cut added J, and a live peer fell behind the
//!   floor for good). Two rules keep the residual what it was. The file is
//!   never marked clean while a floor is live, [`CounterStore::shutdown`]
//!   included: read as clean, it would let `on_receive` take a packet from
//!   before the cut again. And a counter accepted under a live floor is
//!   committed before the call returns, so a packet a cut lost is taken once
//!   more, not once more per cut. Neither outlasts the cut's one jump: an
//!   orderly stop writes flag 0x02 and, in the record of each peer with a
//!   floor, what is left of its jump. The next open carries those floors on,
//!   and nothing else jumps. So a peer costs at most J commits per cut, and
//!   one that stays silent costs none.
//! - **A3 — the `msg_seq` epoch source.** [`CounterStore::next_announce_counter`]
//!   is the §4 epoch source: each call returns a fresh, strictly greater
//!   value that is already durable (fsync) when returned, and refuses with
//!   [`CounterError::RestoreFloorRequired`] while a state-absent restore has
//!   no floor — during which **nothing is sealed** (L5 queues outbound work
//!   as `restore_pending`). [`CounterStore::announce_last`] is the read-only
//!   value L5 records at clean close and compares at the next open.
//!
//! Counter state is protocol state, not secret (§13 `counters` file, 0600 /
//! the Cat-1 NVS map) — no zeroize handling in this module.
//!
//! File format v1 (fixed-field binary, fail-closed parse per §12 rules 1/7):
//! `magic "111c"(4) ‖ version=0x01(1) ‖ clean_flag(1) ‖ announce_last LE(8) ‖
//! traffic_base LE(8) ‖ batch_n LE(8) ‖ peer_count LE(4)` then per peer
//! `node_id(32) ‖ send_last LE(8) ‖ recv_high LE(8) ‖ recv_bitmap LE(4)`.
//! Under clean_flag 0x02 a non-zero `recv_bitmap` with bit 0 clear is not a
//! bitmap: its other bits are what is left of the peer's A12 jump, and every
//! counter ≤ `recv_high` counts as seen. (A peer something was received from
//! has bit 0 set.) An older release reads 0x02 as unclean and jumps.
//! `announce_last`/`send_last` hold the LAST committed/emitted value; the
//! next announce/packet uses +1 (§6.2: initial value 0, genesis announce
//! uses 1). Writes are atomic (temp + fsync + rename + dir fsync, §13).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use crate::keyset::NodeId;

/// §8.4 — the state-absent restore safety margin: `counter = floor + 1024`,
/// and the same jump applied to per-peer traffic send-counters on new
/// sessions. Over-jumping is harmless — gaps only advance windows.
pub const RESTORE_JUMP: u64 = 1024;

/// §6.5 — the sliding acceptance window width (LoRaWAN/IPsec class; Briar
/// confirms 32-entry windows at mesh scale).
pub const WINDOW_SIZE: u32 = 32;

/// §6.5 — default batch-commit interval N (packets) for per-peer traffic
/// counters/windows. The unclean-reboot forward jump J equals the persisted
/// N (satisfying J ≥ N at the spec's minimum; the ≤N stale-window
/// re-acceptance residual is §6.5's own, handed to Layer 5 idempotency).
pub const DEFAULT_BATCH_N: u64 = 64;

/// Parse/insert guard (§12 rule 7): the counters file never holds more peer
/// records than this. Traffic peers are expected ⊆ the §6.3 pinning set
/// (default cap 256); this guard exists only to bound hostile/corrupt input.
/// A stranger gets no record ([`CounterStore::observe_stranger`],
/// [`CounterStore::next_stranger_counter`]), and a full table drops the
/// records it need not keep before it refuses a peer
/// ([`CounterStore::keep_peers`]).
pub const MAX_COUNTER_PEERS: usize = 1024;

/// §13 — the identity-dir file name for counter state (0600; protocol state,
/// not secret).
pub const COUNTERS_FILE: &str = "counters";

const MAGIC: [u8; 4] = *b"111c";
const FORMAT_VERSION: u8 = 0x01;
/// Header: magic(4) ‖ version(1) ‖ clean_flag(1) ‖ announce_last(8) ‖
/// traffic_base(8) ‖ batch_n(8) ‖ peer_count(4).
const HEADER_LEN: usize = 4 + 1 + 1 + 8 + 8 + 8 + 4;
/// Peer record: node_id(32) ‖ send_last(8) ‖ recv_high(8) ‖ recv_bitmap(4).
const PEER_RECORD_LEN: usize = 32 + 8 + 8 + 4;

const CLEAN_SHUTDOWN: u8 = 0x01;
const DIRTY_RUNNING: u8 = 0x00;
/// An orderly stop with A12 floors live: everything is in the file, so no
/// send counter jumps, and only the marked peers get a floor again.
const STOPPED_FLOORED: u8 = 0x02;

// ---------------------------------------------------------------------------
// §6.5 — the 32-entry sliding acceptance window
// ---------------------------------------------------------------------------

/// §6.5 — the sliding acceptance window over a peer's traffic counters:
/// `high` is the greatest counter accepted so far; bit `i` of `bitmap`
/// records whether counter `high - i` was accepted (bit 0 ⇔ `high` itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiveWindow {
    high: u64,
    bitmap: u32,
}

/// §6.5 window rejection reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowReject {
    /// The counter was already consumed (replay).
    Replayed,
    /// The counter fell behind the trailing edge of the 32-entry window.
    OutsideWindow,
}

impl std::fmt::Display for WindowReject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WindowReject::Replayed => write!(f, "§6.5: counter already consumed (replay)"),
            WindowReject::OutsideWindow => {
                write!(f, "§6.5: counter behind the 32-entry acceptance window")
            }
        }
    }
}

impl std::error::Error for WindowReject {}

/// L5 amendment A11 — the window's verdict on a verified packet's counter
/// ([`CounterStore::observe_counter`]). Bookkeeping, never rejection: the
/// caller processes `msg_seq` content whatever the verdict (its own §4
/// receive state is the replay authority), and only a `Fresh` packet may
/// attribute a connection, answer a card request or trigger a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// The window accepted the counter (above high-water, or an unseen slot
    /// inside the window); its state advanced exactly as
    /// [`CounterStore::on_receive`] would have. Also (A12, after an unclean
    /// open) a counter behind the jumped window but above the peer's
    /// persisted high-water and unseen since the open: recorded in the
    /// floor window, and committed.
    Fresh,
    /// The window would reject the counter (already seen, or 32 or more
    /// behind high-water) and no A12 floor admits it; nothing changed.
    Stale,
}

impl ReceiveWindow {
    /// A fresh window (nothing received yet).
    pub fn new() -> Self {
        ReceiveWindow { high: 0, bitmap: 0 }
    }

    /// Rebuild a window from its persisted parts (the `counters` and `peers`
    /// files both serialize `high ‖ bitmap`).
    pub(crate) fn from_raw(high: u64, bitmap: u32) -> Self {
        ReceiveWindow { high, bitmap }
    }

    /// The greatest counter accepted so far.
    pub fn high(&self) -> u64 {
        self.high
    }

    /// The raw acceptance bitmap (bit `i` ⇔ counter `high - i` accepted).
    pub fn bitmap(&self) -> u32 {
        self.bitmap
    }

    /// Offer a received counter: accept it (advancing the window) or reject
    /// it as a replay / too-old frame. Counter values above `high` slide the
    /// window forward (gaps are harmless — they only advance the window).
    pub fn offer(&mut self, counter: u64) -> Result<(), WindowReject> {
        if counter > self.high {
            let shift = counter - self.high;
            self.bitmap = if shift >= u64::from(WINDOW_SIZE) {
                1
            } else {
                (self.bitmap << shift) | 1
            };
            self.high = counter;
            return Ok(());
        }
        let d = self.high - counter;
        if d >= u64::from(WINDOW_SIZE) {
            return Err(WindowReject::OutsideWindow);
        }
        let bit = 1u32 << d;
        if self.bitmap & bit != 0 {
            return Err(WindowReject::Replayed);
        }
        self.bitmap |= bit;
        Ok(())
    }

    /// Every counter up to `counter` (at most the high-water) counts as seen.
    fn close_below(&mut self, counter: u64) {
        let ahead = u32::try_from(self.high.saturating_sub(counter));
        let seen = ahead.ok().and_then(|n| u32::MAX.checked_shl(n));
        self.bitmap |= seen.unwrap_or(0);
    }

    /// §6.5 unclean-reboot receive-side forward jump: the high-water advances
    /// by `jump` and the bitmap travels with it (a jump only advances the
    /// window). Saturates at u64::MAX — 2^64 packets is not a reachable state.
    pub fn jump_forward(&mut self, jump: u64) {
        self.bitmap = if jump >= u64::from(WINDOW_SIZE) {
            0
        } else {
            self.bitmap << jump
        };
        self.high = self.high.saturating_add(jump);
    }
}

impl Default for ReceiveWindow {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Counter-store errors. The store fails closed: any corrupt persisted state
/// is an error, never a guess (§12 rule 1; §13 boot integrity).
#[derive(Debug)]
pub enum CounterError {
    /// §13 — the `counters` file does not exist on the `open` path; the
    /// caller distinguishes fresh keygen ([`CounterStore::create`]) from
    /// state-absent restore ([`CounterStore::restore_pending`]).
    NotFound,
    /// The file exists where a constructor requires absence (§13
    /// never-overwrite / boot-integrity discipline).
    AlreadyExists,
    /// Fail-closed parse rejection (§12 rules 1/7).
    Corrupt(&'static str),
    /// §8.4 — a state-absent restore MUST NOT announce before the counter
    /// floor is set (`set_restore_floor`), and writes no counter state
    /// before it either (`shutdown` / `commit` / the batch commit refuse).
    RestoreFloorRequired,
    /// `set_restore_floor` called on a store not in the restore-pending state.
    FloorAlreadySet,
    /// A counter would exceed u64::MAX — fail closed. (A §8.4 floor is
    /// gossip/operator input, i.e. untrusted; the addition is checked.)
    Overflow,
    /// §12 rule 7 guard — more than [`MAX_COUNTER_PEERS`] traffic peers, all
    /// of them to be kept ([`CounterStore::keep_peers`]).
    TooManyPeers,
    /// §6.5 — the acceptance window rejected the packet.
    Window(WindowReject),
    /// Filesystem failure on commit.
    Io(io::Error),
}

impl std::fmt::Display for CounterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CounterError::NotFound => write!(f, "§13: counters file not found"),
            CounterError::AlreadyExists => {
                write!(f, "§13: counters file already exists (never overwrite)")
            }
            CounterError::Corrupt(why) => write!(f, "§12: corrupt counters file: {why}"),
            CounterError::RestoreFloorRequired => {
                write!(
                    f,
                    "§8.4: no announce and no counter commit before the restore floor is set"
                )
            }
            CounterError::FloorAlreadySet => {
                write!(f, "§8.4: restore floor already set / not restore-pending")
            }
            CounterError::Overflow => write!(f, "counter would exceed u64::MAX"),
            CounterError::TooManyPeers => write!(f, "§12: traffic-peer guard exceeded"),
            CounterError::Window(e) => write!(f, "{e}"),
            CounterError::Io(e) => write!(f, "counters commit failed: {e}"),
        }
    }
}

impl std::error::Error for CounterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CounterError::Window(e) => Some(e),
            CounterError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for CounterError {
    fn from(e: io::Error) -> Self {
        CounterError::Io(e)
    }
}

// ---------------------------------------------------------------------------
// §6.5 — per-peer traffic state
// ---------------------------------------------------------------------------

/// §6.5 per-peer traffic state: `send_last` is the last counter this node
/// emitted to the peer (the next packet uses +1) plus the receive window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerTraffic {
    send_last: u64,
    window: ReceiveWindow,
}

impl PeerTraffic {
    /// The last send counter emitted to this peer (next packet uses +1).
    pub fn send_last(&self) -> u64 {
        self.send_last
    }

    /// The per-peer receive window (§6.5).
    pub fn receive_window(&self) -> ReceiveWindow {
        self.window
    }

    /// Jump the receive window (§6.5); what it was is the peer's A12 floor.
    fn jump_receive(&mut self, jump: u64) -> UncleanFloor {
        let floor = UncleanFloor {
            floor: self.window.high,
            window: self.window,
        };
        self.window.jump_forward(jump);
        floor
    }
}

/// L5 amendment A12 — one peer's unclean floor (see
/// [`CounterStore::unclean_floor`]). While it lives, `window` is what the
/// file holds for the peer.
#[derive(Debug, Clone, Copy)]
struct UncleanFloor {
    /// The receive high-water as persisted at the unclean open: a counter at
    /// or below it is never judged fresh through the floor.
    floor: u64,
    /// The §6.5 window on the un-jumped timeline: seeded from the persisted
    /// window, then fed every counter accepted since the open.
    window: ReceiveWindow,
}

impl UncleanFloor {
    /// The peer's window as a [`STOPPED_FLOORED`] file holds it (module docs,
    /// file format): the real high-water, and what is left of the jump.
    fn stopped(&self, jumped_high: u64) -> ReceiveWindow {
        let left = jumped_high.saturating_sub(self.window.high);
        let left = left.clamp(1, u64::from(u32::MAX >> 1)) as u32;
        ReceiveWindow {
            high: self.window.high,
            bitmap: left << 1,
        }
    }
}

// ---------------------------------------------------------------------------
// The counter store (§6.2 announce counter + §6.5 traffic counters)
// ---------------------------------------------------------------------------

/// §6.2/§6.5/§8.4 — the persistent counter store bound to the identity dir's
/// `counters` file (0600). See the module docs for the commit discipline,
/// the unclean-reboot jump, and the restore floor rules.
///
/// Concurrency: single-writer. The host serializes access (one `111d`
/// identity owner); the temp file name is fixed, so concurrent writers would
/// be an integration bug, not a handled case.
pub struct CounterStore {
    dir: PathBuf,
    announce_last: u64,
    traffic_base: u64,
    restore_pending: bool,
    peers: HashMap<NodeId, PeerTraffic>,
    dirty_packets: u64,
    batch_n: u64,
    /// True while the persisted flag says the run ended in order (fresh
    /// create, restore floor set, or shutdown — no emission since). The first
    /// traffic operation flips the file to DIRTY_RUNNING before proceeding, so
    /// a crash after any emission is always seen as unclean at the next open.
    clean_on_disk: bool,
    /// L5 amendment A12 — per persisted peer, its receive window as persisted
    /// at an unclean open (the high-water is the peer's *unclean floor*),
    /// advanced by every counter accepted since. Dropped per peer once its
    /// counters reach the jumped high-water. At most one entry per persisted
    /// peer (≤ [`MAX_COUNTER_PEERS`]); empty after a clean open. While it is
    /// not empty the file is never marked clean ([`Self::persist`]).
    unclean_floors: HashMap<NodeId, UncleanFloor>,
    /// The peers whose records a full table never drops
    /// ([`Self::keep_peers`]); until the host names them, none is dropped.
    keep: Option<HashSet<NodeId>>,
}

impl CounterStore {
    /// §13 — create a fresh counter file for a never-before-deployed
    /// identity: announce counter 0 committed (the genesis announce will use
    /// 1, §6.2). Fails if the file already exists (never overwrite).
    pub fn create(dir: &Path) -> Result<Self, CounterError> {
        let path = dir.join(COUNTERS_FILE);
        if path.exists() {
            return Err(CounterError::AlreadyExists);
        }
        let mut store = CounterStore {
            dir: dir.to_path_buf(),
            announce_last: 0,
            traffic_base: 0,
            restore_pending: false,
            peers: HashMap::new(),
            dirty_packets: 0,
            batch_n: DEFAULT_BATCH_N,
            clean_on_disk: false,
            unclean_floors: HashMap::new(),
            keep: None,
        };
        // Initial commit: counter 0 durable. Persisted CLEAN — nothing has been
        // emitted yet, so the first open() must not read this as a crash
        // (reviewer fix: the §6.5 unclean jump is for real crashes only).
        store.persist(CLEAN_SHUTDOWN)?;
        Ok(store)
    }

    /// §13/§8.4 — open an existing counter file (state-present case: reused
    /// as-is). Fails [`CounterError::NotFound`] when absent.
    ///
    /// Unless the previous run ended in [`Self::shutdown`], this applies the
    /// §6.5 unclean-reboot jump J = N (≥ N) to every per-peer send counter
    /// and receive high-water — the announce counter is NOT jumped (§6.2
    /// sync-commits it before transmit, so it is never uncommitted). It also
    /// records each persisted peer's L5 A12 unclean floor (see
    /// [`Self::observe_counter`]); after a shutdown with floors live, only
    /// those floors, and what is left of their jumps, come back. The file is
    /// then re-marked dirty/running so a crash from here reads as unclean at
    /// the next open; it takes the send-side jump, and keeps the receive
    /// windows as they were.
    pub fn open(dir: &Path) -> Result<Self, CounterError> {
        let path = dir.join(COUNTERS_FILE);
        if !path.exists() {
            return Err(CounterError::NotFound);
        }
        let bytes = fs::read(&path)?;
        let parsed = parse_file(&bytes)?;
        let mut store = CounterStore {
            dir: dir.to_path_buf(),
            announce_last: parsed.announce_last,
            traffic_base: parsed.traffic_base,
            restore_pending: false,
            peers: parsed.peers,
            dirty_packets: 0,
            batch_n: parsed.batch_n,
            clean_on_disk: false,
            unclean_floors: HashMap::new(),
            keep: None,
        };
        if !parsed.clean {
            store.apply_unclean_jump();
        }
        for (id, left) in parsed.floors {
            if let Some(entry) = store.peers.get_mut(&id) {
                store.unclean_floors.insert(id, entry.jump_receive(left));
            }
        }
        // Mark dirty/running (and commit the send jump, if any) immediately.
        store.persist(DIRTY_RUNNING)?;
        Ok(store)
    }

    /// §8.4 — the state-absent restore entry point: a store that refuses to
    /// issue announce counters until [`Self::set_restore_floor`] commits the
    /// floor + 1024 jump. No file is written until then. Fails
    /// [`CounterError::AlreadyExists`] if a counters file is present (that is
    /// the state-present case — use [`Self::open`]).
    pub fn restore_pending(dir: &Path) -> Result<Self, CounterError> {
        let path = dir.join(COUNTERS_FILE);
        if path.exists() {
            return Err(CounterError::AlreadyExists);
        }
        Ok(CounterStore {
            dir: dir.to_path_buf(),
            announce_last: 0,
            traffic_base: 0,
            restore_pending: true,
            peers: HashMap::new(),
            dirty_packets: 0,
            batch_n: DEFAULT_BATCH_N,
            clean_on_disk: false,
            unclean_floors: HashMap::new(),
            keep: None,
        })
    }

    /// §8.4 (normative) — set the restore counter floor for a state-absent
    /// recovery: commits `announce_last = floor + 1024` (safety margin;
    /// over-jumping is harmless) and `traffic_base = 1024` so per-peer send
    /// counters on new sessions take the same jump. The floor is learned from
    /// mesh-gossiped copies of the node's own prior announces where a mesh
    /// exists, else operator-supplied, else 0 only for a never-before-deployed
    /// identity. Committed (fsync) BEFORE returning — this state authorizes
    /// every future announce, so it takes the §6.2 sync-commit discipline.
    /// A failed commit leaves the store restore-pending (nothing issued).
    pub fn set_restore_floor(&mut self, floor: u64) -> Result<(), CounterError> {
        if !self.restore_pending {
            return Err(CounterError::FloorAlreadySet);
        }
        let announce_last = floor
            .checked_add(RESTORE_JUMP)
            .ok_or(CounterError::Overflow)?;
        let prior = (self.announce_last, self.traffic_base);
        self.announce_last = announce_last;
        self.traffic_base = RESTORE_JUMP;
        self.restore_pending = false;
        // Quiescent state (no emissions yet) — persisted CLEAN, see create().
        if let Err(e) = self.persist(CLEAN_SHUTDOWN) {
            (self.announce_last, self.traffic_base) = prior;
            self.restore_pending = true;
            return Err(e);
        }
        Ok(())
    }

    /// §6.2 (normative) — the announce sequence counter. The next value is
    /// committed synchronously (fsync) BEFORE this call returns it, so the
    /// announce it authorizes is never transmitted ahead of its own counter
    /// state (panel seams#1). On any commit failure the in-memory value rolls
    /// back and no value is issued. Errors [`CounterError::RestoreFloorRequired`]
    /// while a state-absent restore has no floor set (§8.4).
    ///
    /// **Also the Layer 5 `msg_seq` epoch source (L5 §4, amendment A3).** A
    /// value returned here is fresh (strictly greater than every value issued
    /// before it, across clean and unclean restarts and across a floored
    /// restore — floor + 1024 + 1 at least) and already durable, so an epoch
    /// minted from it can never repeat for new content. L5 mints one per store
    /// open under its §4 conditions; the call costs one fsync. Callers MUST
    /// treat [`CounterError::RestoreFloorRequired`] as "seal nothing": no
    /// announce, no epoch, no traffic until [`Self::set_restore_floor`] has
    /// committed (L5 keeps outbound items queued, reason `restore_pending`).
    pub fn next_announce_counter(&mut self) -> Result<u64, CounterError> {
        self.mark_running()?;
        if self.restore_pending {
            return Err(CounterError::RestoreFloorRequired);
        }
        let next = self
            .announce_last
            .checked_add(1)
            .ok_or(CounterError::Overflow)?;
        self.announce_last = next;
        if let Err(e) = self.persist(DIRTY_RUNNING) {
            self.announce_last = next - 1; // next ≥ 1: this is the prior value
            return Err(e);
        }
        Ok(next)
    }

    /// §6.5 — the per-peer send counter for the next protected packet (the
    /// value carried in the AEAD associated data, §6.4). Batch-committed every
    /// N packets; a commit failure is reported and the caller MUST NOT
    /// transmit the packet (the in-memory counter stays advanced — a gap is
    /// harmless, a reused counter is not).
    pub fn next_send_counter(&mut self, peer: &NodeId) -> Result<u64, CounterError> {
        self.mark_running()?;
        let entry = self.peer_entry(*peer)?;
        let next = entry
            .send_last
            .checked_add(1)
            .ok_or(CounterError::Overflow)?;
        entry.send_last = next;
        self.tick_and_maybe_commit()?;
        Ok(next)
    }

    /// §6.5 — offer a received packet counter: accepted (window advanced) or
    /// rejected as replay/too-old. Batch-committed with the send side.
    ///
    /// The unclean-reboot jump binds here unchanged: the gap below the jumped
    /// window stays rejected (L5 amendment A12 changes only
    /// [`Self::observe_counter`]'s verdict). An accepted counter also enters
    /// the peer's A12 floor window while one is live — so that a caller
    /// mixing both calls can never see a counter accepted here judged fresh
    /// again there — and is then committed before this returns.
    pub fn on_receive(&mut self, peer: &NodeId, counter: u64) -> Result<(), CounterError> {
        self.mark_running()?;
        let entry = self.peer_entry(*peer)?;
        entry.window.offer(counter).map_err(CounterError::Window)?;
        self.note_accepted(peer, counter)
    }

    /// L5 amendment A11 — offer a verified packet's counter to the §6.5
    /// window and report the verdict instead of rejecting.
    ///
    /// A counter the window accepts advances it exactly as
    /// [`Self::on_receive`] does (same window logic, same dirty-mark, same
    /// batch-commit tick) and returns [`Freshness::Fresh`]. A counter the
    /// window would reject — already seen, or [`WINDOW_SIZE`] or more behind
    /// high-water — returns `Ok(`[`Freshness::Stale`]`)` and changes NOTHING
    /// (not the window, not the batch tick, not the on-disk clean flag),
    /// unless A12 below judges it fresh.
    ///
    /// **L5 amendment A12 — after an unclean open.** A counter that falls
    /// behind the jumped window (never one the window holds as seen) is
    /// judged against the peer's unclean floor ([`Self::unclean_floor`]): at
    /// or below the persisted high-water ⇒ `Stale`; above it ⇒ offered to
    /// the floor window. Unseen there ⇒ `Fresh`, recorded in that window and
    /// committed before this returns, and a second observation of the same
    /// counter is `Stale`, also after another cut. Seen there, or
    /// [`WINDOW_SIZE`] or more behind the highest counter accepted since the
    /// open ⇒ `Stale`, nothing changed. So a live peer that was not restarted
    /// is fresh again at once instead of after up to 32 packets. Residual:
    /// one of the last ≤ N pre-crash packets, replayed after the crash, is
    /// judged `Fresh` once (module docs, A12).
    ///
    /// Errors are the store's own, never a replay verdict:
    /// [`CounterError::TooManyPeers`] for a new peer past the guard, and
    /// commit/I-O failures — from the dirty-mark (nothing advanced) or from
    /// the commit (the in-memory window has already advanced, exactly as with
    /// `on_receive`).
    ///
    /// Call it only AFTER the packet's sender authentication has verified
    /// (L5 §3: `pair_mac` first — a forged sender must never move a peer's
    /// window).
    pub fn observe_counter(
        &mut self,
        peer: &NodeId,
        counter: u64,
    ) -> Result<Freshness, CounterError> {
        // Read-only verdict first: a stale counter touches no state at all. A
        // peer with no entry yet has an empty window, which accepts any
        // counter (§6.5), so only known peers can be stale.
        if let Some(t) = self.peers.get(peer) {
            let mut probe = t.window;
            match probe.offer(counter) {
                Ok(()) => {}
                Err(WindowReject::Replayed) => return Ok(Freshness::Stale),
                // A12: behind the window — after an unclean open this may be
                // a live counter in the gap the receive jump opened.
                Err(WindowReject::OutsideWindow) => {
                    return self.unclean_floor_verdict(peer, counter);
                }
            }
        }
        // Fresh: exactly the on_receive path.
        self.mark_running()?;
        let entry = self.peer_entry(*peer)?;
        if entry.window.offer(counter).is_err() {
            // Unreachable after the probe above (single-writer store); kept
            // typed so no input can panic.
            return Ok(Freshness::Stale);
        }
        self.note_accepted(peer, counter)?;
        Ok(Freshness::Fresh)
    }

    /// [`Self::observe_counter`] for a peer the host knows. The first counter
    /// taken from it counts everything below as seen, committed before this
    /// returns: until now the peer may have been a stranger, whose packets
    /// left no record ([`Self::observe_stranger`]), and a copy of one of them
    /// must not be fresh now that the peer is known.
    pub fn observe_known(
        &mut self,
        peer: &NodeId,
        counter: u64,
    ) -> Result<Freshness, CounterError> {
        let first = self.received_high(peer).is_none();
        let judged = self.observe_counter(peer, counter);
        // (taken, whether or not it could be committed)
        let first = first && self.received_high(peer).is_some();
        if first {
            if let Some(t) = self.peers.get_mut(peer) {
                t.window.close_below(counter);
            }
            if let Some(f) = self.unclean_floors.get_mut(peer) {
                f.window.close_below(counter);
            }
        }
        let verdict = judged?;
        if first {
            self.commit()?;
        }
        Ok(verdict)
    }

    /// [`Self::observe_counter`] for a sender the host does not know (Layer 5
    /// §7.2 (3): whoever reaches the node can mint any number of them). A
    /// peer without a record gets none, and its counter is `Fresh` each time
    /// it comes: the host lets a stranger's packet attribute nothing. It calls
    /// `observe_known` once it keeps something of the peer.
    pub fn observe_stranger(
        &mut self,
        peer: &NodeId,
        counter: u64,
    ) -> Result<Freshness, CounterError> {
        if self.peers.contains_key(peer) {
            self.observe_known(peer, counter)
        } else {
            Ok(Freshness::Fresh)
        }
    }

    /// [`Self::next_send_counter`] for an answer to a stranger (Layer 5 §7.3:
    /// a refused `ENROLL`). A peer without a record gets none: the value is
    /// the next [`Self::traffic_base`], one sequence for all strangers, so no
    /// value is used twice with any of them, and one that gets a record later
    /// starts above every value it was sent. Batch-committed, and covered by
    /// the §6.5 jump, as a send counter is.
    pub fn next_stranger_counter(&mut self, peer: &NodeId) -> Result<u64, CounterError> {
        if self.peers.contains_key(peer) {
            return self.next_send_counter(peer);
        }
        self.mark_running()?;
        let next = self
            .traffic_base
            .checked_add(1)
            .ok_or(CounterError::Overflow)?;
        self.traffic_base = next;
        self.tick_and_maybe_commit()?;
        Ok(next)
    }

    /// Name the peers whose records stay whatever happens (the host's
    /// contacts, pending requests, pairs and hub; each call replaces the
    /// last). From then on a full table makes room by dropping every other
    /// record: now, if it is full, and whenever it is full again. Nothing is
    /// dropped before the first call.
    ///
    /// No send counter comes back with a dropped record
    /// ([`Self::make_room`]); what it knew of received counters is lost, so
    /// the host first keeps [`Self::received_high`] of a peer it took
    /// anything from.
    pub fn keep_peers(&mut self, keep: HashSet<NodeId>) {
        self.keep = Some(keep);
        if self.peers.len() >= MAX_COUNTER_PEERS {
            // Not committed (a full disk): the next new peer tries again.
            let _ = self.make_room();
        }
    }

    /// The highest counter taken from `peer`, without a §6.5 jump in it;
    /// `None` when nothing was. (0 is no peer's: the first one sent is 1.)
    pub fn received_high(&self, peer: &NodeId) -> Option<u64> {
        let w = match self.unclean_floors.get(peer) {
            Some(f) => f.window,
            None => self.peers.get(peer)?.window,
        };
        (w.high != 0).then_some(w.high)
    }

    /// L5 amendment A12 — the peer's unclean floor: its receive high-water as
    /// persisted at an unclean open, for as long as that floor still decides
    /// [`Self::observe_counter`] verdicts. `None` after a clean open, for a
    /// peer absent from the persisted file (its window starts empty), and
    /// once the peer's counters have reached the jumped high-water. A restart
    /// before that opens on a new floor, the highest counter accepted so far:
    /// with what is left of the jump after an orderly stop, with a whole one
    /// after a cut.
    pub fn unclean_floor(&self, peer: &NodeId) -> Option<u64> {
        self.unclean_floors.get(peer).map(|f| f.floor)
    }

    /// §6.5 — clean-shutdown commit: uncommitted state is flushed and the
    /// file is marked clean, so the next [`Self::open`] applies NO forward
    /// jump. The host MUST call this on every orderly stop.
    ///
    /// While an A12 unclean floor is live the file is marked stopped with
    /// floors instead, and the next open carries them on: packets from before
    /// the earlier cut may still be missing from the file.
    ///
    /// While restore-pending (§8.4) it refuses with
    /// [`CounterError::RestoreFloorRequired`] and writes nothing: the
    /// state-absent case must still read as absent at the next start (a
    /// clean file with `announce_last = 0` would re-issue counter 1). Hosts
    /// check [`Self::is_restore_pending`] and skip the call.
    pub fn shutdown(&mut self) -> Result<(), CounterError> {
        self.persist(CLEAN_SHUTDOWN)?;
        self.dirty_packets = 0;
        Ok(())
    }

    /// Force a batch commit now (the file stays marked dirty/running).
    /// Refuses with [`CounterError::RestoreFloorRequired`] while
    /// restore-pending (§8.4: no file is written until the floor is set) —
    /// as does the every-N batch commit inside the traffic calls, whose
    /// in-memory state has then already advanced (the documented
    /// commit-failure contract).
    pub fn commit(&mut self) -> Result<(), CounterError> {
        self.persist(DIRTY_RUNNING)?;
        self.dirty_packets = 0;
        Ok(())
    }

    /// The last committed announce counter (next announce uses +1).
    /// Read-only: never mints or commits. L5 §4 records this value at clean
    /// close and compares it at the next store open — a mismatch (e.g. a
    /// `store.db` restored onto a live identity) mints a new epoch (A3).
    pub fn announce_last(&self) -> u64 {
        self.announce_last
    }

    /// The value new per-peer send counters start from: 0, or
    /// [`RESTORE_JUMP`] after a state-absent restore (§8.4); raised by the
    /// §6.5 jump, by [`Self::next_stranger_counter`], and past the send
    /// counters of dropped records ([`Self::keep_peers`]).
    pub fn traffic_base(&self) -> u64 {
        self.traffic_base
    }

    /// True while a state-absent restore has no floor set (§8.4).
    pub fn is_restore_pending(&self) -> bool {
        self.restore_pending
    }

    /// Per-peer traffic state, if the peer is known.
    pub fn peer_traffic(&self, peer: &NodeId) -> Option<PeerTraffic> {
        self.peers.get(peer).copied()
    }

    /// Number of tracked traffic peers.
    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    /// The batch-commit interval N in packets (§6.5).
    pub fn batch_n(&self) -> u64 {
        self.batch_n
    }

    /// Set the batch-commit interval N. Takes effect immediately in memory
    /// and is persisted at the next commit — call [`Self::commit`] to make a
    /// changed N durable now (the unclean-reboot jump J reads the persisted
    /// N, keeping J ≥ N true for the state actually on disk).
    pub fn set_batch_n(&mut self, n: NonZeroU64) {
        self.batch_n = n.get();
    }

    fn peer_entry(&mut self, id: NodeId) -> Result<&mut PeerTraffic, CounterError> {
        if !self.peers.contains_key(&id) && self.peers.len() >= MAX_COUNTER_PEERS {
            self.make_room()?;
            if self.peers.len() >= MAX_COUNTER_PEERS {
                return Err(CounterError::TooManyPeers);
            }
        }
        Ok(self.peers.entry(id).or_insert(PeerTraffic {
            send_last: self.traffic_base,
            window: ReceiveWindow::new(),
        }))
    }

    /// Drop every record that is not in the kept set. The base goes up to the
    /// highest send counter among them, so a new record of any of those peers
    /// starts above everything it was sent; it is committed before this
    /// returns, because a cut may not take a base back that a counter was
    /// already given from. A failed commit drops nothing.
    fn make_room(&mut self) -> Result<(), CounterError> {
        let Some(keep) = &self.keep else {
            return Ok(());
        };
        let (kept, dropped): (HashMap<_, _>, HashMap<_, _>) = self
            .peers
            .iter()
            .map(|(id, t)| (*id, *t))
            .partition(|(id, _)| keep.contains(id));
        if dropped.is_empty() {
            return Ok(());
        }
        let sent = dropped.values().map(|t| t.send_last);
        let base = sent.fold(self.traffic_base, u64::max);
        let mut floors = self.unclean_floors.clone();
        floors.retain(|id, _| kept.contains_key(id));
        let before = (
            std::mem::replace(&mut self.peers, kept),
            std::mem::replace(&mut self.unclean_floors, floors),
            std::mem::replace(&mut self.traffic_base, base),
        );
        if let Err(e) = self.commit() {
            (self.peers, self.unclean_floors, self.traffic_base) = before;
            return Err(e);
        }
        Ok(())
    }

    fn tick_and_maybe_commit(&mut self) -> Result<(), CounterError> {
        self.dirty_packets += 1;
        if self.dirty_packets >= self.batch_n {
            self.commit()?;
        }
        Ok(())
    }

    /// A12 — the verdict on a counter behind the peer's jumped window: fresh
    /// only above its unclean floor and unseen in the floor window, where it
    /// is then recorded and committed. A stale verdict changes nothing
    /// (`offer` mutates only on acceptance).
    fn unclean_floor_verdict(
        &mut self,
        peer: &NodeId,
        counter: u64,
    ) -> Result<Freshness, CounterError> {
        let Some(f) = self.unclean_floors.get_mut(peer) else {
            return Ok(Freshness::Stale);
        };
        if counter > f.floor && f.window.offer(counter).is_ok() {
            self.commit()?;
            Ok(Freshness::Fresh)
        } else {
            Ok(Freshness::Stale)
        }
    }

    /// Book a counter the §6.5 window just accepted: one batch tick, or, under
    /// a live A12 floor, a commit at once.
    ///
    /// The counter is mirrored into the peer's floor window, and the floor is
    /// dropped once the peer's counters reach the jumped high-water: from
    /// then on every counter behind the window is behind the floor window
    /// too, so the floor can no longer change a verdict. The window accepted
    /// `counter`, so it is unseen in the floor window and inside or above it.
    fn note_accepted(&mut self, peer: &NodeId, counter: u64) -> Result<(), CounterError> {
        let high = self.peers.get(peer).map(|t| t.window.high);
        let Some(f) = self.unclean_floors.get_mut(peer) else {
            return self.tick_and_maybe_commit();
        };
        let _ = f.window.offer(counter);
        if high.is_none_or(|high| f.window.high >= high) {
            self.unclean_floors.remove(peer);
        }
        self.commit()
    }

    /// §6.5 — the unclean-reboot conservative forward jump, J = N (≥ N), on
    /// send-side counters and receive-side high-waters alike. Never touches
    /// the announce counter (§6.2 sync-commit makes that unnecessary).
    ///
    /// L5 amendment A12: each persisted peer's window is first recorded, as
    /// persisted, as its unclean floor. It judges the counters in the gap a
    /// jump of more than [`WINDOW_SIZE`] opens ([`Self::observe_counter`]),
    /// and it is what the file keeps, so that the next jump, if one comes,
    /// starts from the real high-water again.
    fn apply_unclean_jump(&mut self) {
        let jump = self.batch_n;
        for (id, entry) in self.peers.iter_mut() {
            self.unclean_floors.insert(*id, entry.jump_receive(jump));
            entry.send_last = entry.send_last.saturating_add(jump);
        }
        // §6.5 — the jump MUST cover every uncommitted emission, including
        // sends to a peer first contacted fewer than N operations before the
        // crash (that peer is ABSENT from the persisted file, so the per-peer
        // loop above cannot reach it). Raising the base by J makes any peer
        // created after this reopen start above those lost counters
        // (reviewer fix, wave-3 finding T8#1: without it such a peer's send
        // counter restarted at the old base and its first N packets were
        // dropped as replays).
        self.traffic_base = self.traffic_base.saturating_add(jump);
    }

    /// §13 — atomic write (temp + fsync + rename + dir fsync), 0600.
    /// Never while restore-pending (§8.4: no file until the floor is set).
    ///
    /// A12: a peer with a live unclean floor is written with its un-jumped
    /// window, and the file is then never marked clean: without the jump at
    /// the next open, `on_receive` would take a packet from before the cut
    /// again. An orderly stop marks it [`STOPPED_FLOORED`] instead.
    fn persist(&mut self, clean_flag: u8) -> Result<(), CounterError> {
        if self.restore_pending {
            return Err(CounterError::RestoreFloorRequired);
        }
        let clean_flag = if clean_flag == CLEAN_SHUTDOWN && !self.unclean_floors.is_empty() {
            STOPPED_FLOORED
        } else {
            clean_flag
        };
        // A write that fails leaves either file in place: it counts as clean
        // until a running one is known to be there ([`Self::mark_running`]).
        self.clean_on_disk |= clean_flag != DIRTY_RUNNING;
        let mut buf = Vec::with_capacity(HEADER_LEN + self.peers.len() * PEER_RECORD_LEN);
        buf.extend_from_slice(&MAGIC);
        buf.push(FORMAT_VERSION);
        buf.push(clean_flag);
        buf.extend_from_slice(&self.announce_last.to_le_bytes());
        buf.extend_from_slice(&self.traffic_base.to_le_bytes());
        buf.extend_from_slice(&self.batch_n.to_le_bytes());
        // Bounded by MAX_COUNTER_PEERS at insert/parse.
        buf.extend_from_slice(&(self.peers.len() as u32).to_le_bytes());
        // Deterministic serialization: peers sorted by NodeId.
        let mut entries: Vec<(&NodeId, &PeerTraffic)> = self.peers.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        for (id, t) in entries {
            let window = match self.unclean_floors.get(id) {
                Some(f) if clean_flag == STOPPED_FLOORED => f.stopped(t.window.high),
                Some(f) => f.window,
                None => t.window,
            };
            buf.extend_from_slice(id.as_bytes());
            buf.extend_from_slice(&t.send_last.to_le_bytes());
            buf.extend_from_slice(&window.high.to_le_bytes());
            buf.extend_from_slice(&window.bitmap.to_le_bytes());
        }
        atomic_write_private(&self.dir, COUNTERS_FILE, &buf)?;
        self.clean_on_disk = clean_flag != DIRTY_RUNNING;
        Ok(())
    }

    /// Flip the persisted flag to DIRTY_RUNNING before the first emission
    /// after a clean state (one fsync per session start). Without this, sends
    /// to a never-persisted peer before a crash would be invisible to
    /// `open()`'s unclean detection (wave-3 reviewer fix, T8 finding).
    fn mark_running(&mut self) -> Result<(), CounterError> {
        if self.clean_on_disk {
            self.persist(DIRTY_RUNNING)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Persistence helpers
// ---------------------------------------------------------------------------

struct ParsedFile {
    /// The run ended in [`CounterStore::shutdown`].
    clean: bool,
    /// Peers whose A12 floor was live then, and what is left of its jump.
    floors: Vec<(NodeId, u64)>,
    announce_last: u64,
    traffic_base: u64,
    batch_n: u64,
    peers: HashMap<NodeId, PeerTraffic>,
}

/// Fail-closed parse of the `counters` file (§12 rules 1/7): exact layout,
/// exact length, bounded peer count. The one deliberate exception is the
/// clean flag, which fails SAFE: any value but the two of an orderly stop
/// reads as unclean (cost: a harmless forward jump), never as corrupt.
fn parse_file(bytes: &[u8]) -> Result<ParsedFile, CounterError> {
    if bytes.len() < HEADER_LEN {
        return Err(CounterError::Corrupt("truncated header"));
    }
    if !bytes.starts_with(&MAGIC) {
        return Err(CounterError::Corrupt("bad magic"));
    }
    if bytes[4] != FORMAT_VERSION {
        return Err(CounterError::Corrupt("unknown format version"));
    }
    let floored = bytes[5] == STOPPED_FLOORED;
    let clean = floored || bytes[5] == CLEAN_SHUTDOWN;
    let announce_last = u64::from_le_bytes(bytes[6..14].try_into().expect("8-byte slice"));
    let traffic_base = u64::from_le_bytes(bytes[14..22].try_into().expect("8-byte slice"));
    let batch_n = u64::from_le_bytes(bytes[22..30].try_into().expect("8-byte slice"));
    if batch_n == 0 {
        return Err(CounterError::Corrupt("zero batch interval"));
    }
    let count = u32::from_le_bytes(bytes[30..34].try_into().expect("4-byte slice")) as usize;
    if count > MAX_COUNTER_PEERS {
        return Err(CounterError::Corrupt("peer count over guard"));
    }
    if bytes.len() != HEADER_LEN + count * PEER_RECORD_LEN {
        return Err(CounterError::Corrupt("length mismatch"));
    }
    let mut peers = HashMap::with_capacity(count);
    let mut floors = Vec::new();
    for i in 0..count {
        let off = HEADER_LEN + i * PEER_RECORD_LEN;
        let rec = &bytes[off..off + PEER_RECORD_LEN];
        let id = NodeId::from(<[u8; 32]>::try_from(&rec[..32]).expect("32-byte slice"));
        let send_last = u64::from_le_bytes(rec[32..40].try_into().expect("8-byte slice"));
        let high = u64::from_le_bytes(rec[40..48].try_into().expect("8-byte slice"));
        let mut bitmap = u32::from_le_bytes(rec[48..52].try_into().expect("4-byte slice"));
        if floored && bitmap != 0 && bitmap & 1 == 0 {
            floors.push((id, u64::from(bitmap >> 1)));
            bitmap = u32::MAX;
        }
        peers.insert(
            id,
            PeerTraffic {
                send_last,
                window: ReceiveWindow { high, bitmap },
            },
        );
    }
    Ok(ParsedFile {
        clean,
        floors,
        announce_last,
        traffic_base,
        batch_n,
        peers,
    })
}

/// §13 — atomic identity-dir write: temp file (0600) + fsync + rename + dir
/// fsync, so no partial state is ever visible at the target path and the
/// rename itself is durable. Shared by the counter and pinning stores
/// (crate-internal).
pub(crate) fn atomic_write_private(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    let target = dir.join(name);
    {
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, &target)?;
    // Durability of the rename itself (the directory entry).
    let d = File::open(dir)?;
    d.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU64;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Minimal unique tempdir (deps are frozen — no tempfile crate).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "id111-t4-counters-{tag}-{}-{seq}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn nz(n: u64) -> NonZeroU64 {
        NonZeroU64::new(n).unwrap()
    }

    fn peer(n: u8) -> NodeId {
        NodeId::from([n; 32])
    }

    // ------------------------------------------------------------------
    // §6.5 — window semantics.
    // ------------------------------------------------------------------

    #[test]
    fn window_accepts_slides_and_rejects() {
        let mut w = ReceiveWindow::new();
        w.offer(1).unwrap();
        assert_eq!(w.high(), 1);
        assert_eq!(w.bitmap(), 0b1);
        assert_eq!(w.offer(1), Err(WindowReject::Replayed));
        // Jump ahead: window slides, gap harmless.
        w.offer(3).unwrap();
        assert_eq!(w.high(), 3);
        assert_eq!(w.bitmap(), 0b101); // counters 3 and 1
                                       // In-window gap fill.
        w.offer(2).unwrap();
        assert_eq!(w.bitmap(), 0b111);
        assert_eq!(w.offer(2), Err(WindowReject::Replayed));
        // Far ahead: shift ≥ 32 resets the bitmap to just the new high.
        w.offer(40).unwrap();
        assert_eq!(w.high(), 40);
        assert_eq!(w.bitmap(), 0b1);
        // 40 − 8 = 32: exactly behind the window.
        assert_eq!(w.offer(8), Err(WindowReject::OutsideWindow));
        // 40 − 9 = 31: the trailing edge, still inside.
        w.offer(9).unwrap();
        assert_eq!(w.bitmap() & (1 << 31), 1 << 31);
        // Counter 0 is a legal value on a fresh window.
        let mut w0 = ReceiveWindow::new();
        w0.offer(0).unwrap();
        assert_eq!(w0.offer(0), Err(WindowReject::Replayed));
    }

    #[test]
    fn window_jump_forward_carries_bits() {
        let mut w = ReceiveWindow::new();
        w.offer(8).unwrap();
        w.offer(10).unwrap(); // high = 10, bitmap 0b101 (counters 10, 8)
        w.jump_forward(4);
        assert_eq!(w.high(), 14);
        assert_eq!(w.bitmap(), 0b1010000); // bit4 ⇔ 10, bit6 ⇔ 8
        assert_eq!(w.offer(10), Err(WindowReject::Replayed));
        assert_eq!(w.offer(8), Err(WindowReject::Replayed));
        w.offer(13).unwrap(); // unset bit inside the window: accepted
                              // A jump ≥ 32 clears the bitmap entirely.
        w.jump_forward(32);
        assert_eq!(w.bitmap(), 0);
        assert_eq!(w.high(), 46);
        assert_eq!(w.offer(13), Err(WindowReject::OutsideWindow));
    }

    // ------------------------------------------------------------------
    // §6.2 — announce counter: genesis, durability, sync-commit rule (§14).
    // ------------------------------------------------------------------

    #[test]
    fn announce_counter_genesis_and_durability() {
        let tmp = TempDir::new("genesis");
        let mut store = CounterStore::create(tmp.path()).unwrap();
        // §6.2: initial value 0; the genesis announce uses 1.
        assert_eq!(store.announce_last(), 0);
        assert_eq!(store.next_announce_counter().unwrap(), 1);
        assert_eq!(store.next_announce_counter().unwrap(), 2);
        // Simulate a crash: drop WITHOUT shutdown. The returned values must
        // already be durable — §14's sync-commit rule test: an announce
        // counter value is durable before its announce is transmitted.
        drop(store);
        let mut store = CounterStore::open(tmp.path()).unwrap();
        assert_eq!(store.announce_last(), 2);
        assert_eq!(store.next_announce_counter().unwrap(), 3);
    }

    #[test]
    fn announce_counter_survives_clean_shutdown() {
        let tmp = TempDir::new("clean-announce");
        let mut store = CounterStore::create(tmp.path()).unwrap();
        assert_eq!(store.next_announce_counter().unwrap(), 1);
        store.shutdown().unwrap();
        let mut store = CounterStore::open(tmp.path()).unwrap();
        assert_eq!(store.announce_last(), 1);
        assert_eq!(store.next_announce_counter().unwrap(), 2);
    }

    // ------------------------------------------------------------------
    // §6.5 — batch commit, clean/unclean restart, the J ≥ N forward jump.
    // ------------------------------------------------------------------

    #[test]
    fn unclean_reboot_jumps_send_and_receive_sides() {
        let tmp = TempDir::new("unclean");
        let a = peer(0xa1);
        {
            let mut store = CounterStore::create(tmp.path()).unwrap();
            store.set_batch_n(nz(8));
            // One send + one receive, committed: the jump below starts from
            // this on-disk state (uncommitted state is lost on a crash — the
            // §6.5 stale-window residual, handed to Layer 5 idempotency).
            assert_eq!(store.next_send_counter(&a).unwrap(), 1);
            store.on_receive(&a, 7).unwrap();
            store.commit().unwrap(); // also makes N = 8 durable for the jump
                                     // Three more sends, uncommitted (3 < N = 8 after the commit).
            assert_eq!(store.next_send_counter(&a).unwrap(), 2);
            assert_eq!(store.next_send_counter(&a).unwrap(), 3);
            assert_eq!(store.next_send_counter(&a).unwrap(), 4);
            // Dropped without shutdown ⇒ unclean at next open.
        }
        let mut store = CounterStore::open(tmp.path()).unwrap();
        // Send side jumped past any uncommitted emission: 1 + J(8) → next 10,
        // safely past the uncommitted 2, 3, 4.
        let t = store.peer_traffic(&a).unwrap();
        assert_eq!(t.send_last(), 9);
        assert_eq!(store.next_send_counter(&a).unwrap(), 10);
        // Receive side: high-water 7 + J(8) = 15, bitmap carried (bit8 ⇔ 7).
        let w = store.peer_traffic(&a).unwrap().receive_window();
        assert_eq!(w.high(), 15);
        assert_eq!(w.bitmap(), 1 << 8);
        // The committed-and-consumed counter 7 stays rejected after the jump.
        assert!(matches!(
            store.on_receive(&a, 7),
            Err(CounterError::Window(WindowReject::Replayed))
        ));
        // The gap is harmless: 16 is accepted, sliding the window.
        store.on_receive(&a, 16).unwrap();
        assert_eq!(store.peer_traffic(&a).unwrap().receive_window().high(), 16);
    }

    #[test]
    fn batch_commit_fires_at_n_packets() {
        let tmp = TempDir::new("batchn");
        let a = peer(0xa2);
        {
            let mut store = CounterStore::create(tmp.path()).unwrap();
            store.set_batch_n(nz(4));
            store.commit().unwrap();
            for want in 1..=4u64 {
                assert_eq!(store.next_send_counter(&a).unwrap(), want);
            }
            // The 4th packet hit N: send_last = 4 is on disk. Drop unclean.
        }
        let mut store = CounterStore::open(tmp.path()).unwrap();
        // Unclean jump J = 4 from the committed 4: next = 4 + 4 + 1 = 9.
        assert_eq!(store.peer_traffic(&a).unwrap().send_last(), 8);
        assert_eq!(store.next_send_counter(&a).unwrap(), 9);
    }

    #[test]
    fn clean_shutdown_commits_and_skips_the_jump() {
        let tmp = TempDir::new("clean");
        let a = peer(0xa3);
        {
            let mut store = CounterStore::create(tmp.path()).unwrap();
            assert_eq!(store.next_send_counter(&a).unwrap(), 1);
            assert_eq!(store.next_send_counter(&a).unwrap(), 2);
            assert_eq!(store.next_send_counter(&a).unwrap(), 3);
            store.on_receive(&a, 5).unwrap();
            store.shutdown().unwrap(); // §6.5: batch-commit on clean shutdown
        }
        let store = CounterStore::open(tmp.path()).unwrap();
        let t = store.peer_traffic(&a).unwrap();
        // No jump after a clean shutdown: exactly the committed state.
        assert_eq!(t.send_last(), 3);
        assert_eq!(t.receive_window().high(), 5);
    }

    #[test]
    fn clean_flag_garbage_reads_unclean_not_corrupt() {
        let tmp = TempDir::new("flagbyte");
        let a = peer(0xa4);
        {
            let mut store = CounterStore::create(tmp.path()).unwrap();
            assert_eq!(store.next_send_counter(&a).unwrap(), 1);
            store.shutdown().unwrap();
        }
        // A torn flag byte: 0x77 is neither clean nor a parse error — the
        // fail-safe reading is "unclean", costing one harmless jump.
        let path = tmp.path().join(COUNTERS_FILE);
        let mut bytes = fs::read(&path).unwrap();
        bytes[5] = 0x77;
        fs::write(&path, &bytes).unwrap();
        let mut store = CounterStore::open(tmp.path()).unwrap();
        // J = DEFAULT_BATCH_N = 64: 1 + 64 → next 66.
        assert_eq!(store.next_send_counter(&a).unwrap(), 66);
    }

    // ------------------------------------------------------------------
    // §8.4 — restore: state-absent floor + jump, no-announce-before-floor.
    // ------------------------------------------------------------------

    #[test]
    fn restore_pending_floor_and_jump() {
        let tmp = TempDir::new("restore");
        let mut store = CounterStore::restore_pending(tmp.path()).unwrap();
        // §8.4: the node MUST NOT announce until a counter floor is set.
        assert!(matches!(
            store.next_announce_counter(),
            Err(CounterError::RestoreFloorRequired)
        ));
        // Gossip learned the node's prior announces topped out at 100.
        store.set_restore_floor(100).unwrap();
        // §8.4: counter = floor + 1024, committed before the call returns.
        assert_eq!(store.announce_last(), 100 + RESTORE_JUMP);
        assert_eq!(
            store.next_announce_counter().unwrap(),
            100 + RESTORE_JUMP + 1
        );
        // §8.4: the same jump applies to per-peer traffic send-counters on
        // new sessions — a fresh peer's first packet uses 1024 + 1.
        let a = peer(0xb1);
        assert_eq!(store.traffic_base(), RESTORE_JUMP);
        assert_eq!(store.next_send_counter(&a).unwrap(), RESTORE_JUMP + 1);
        store.shutdown().unwrap();

        // State present after that: reused as-is (§8.4).
        let mut store = CounterStore::open(tmp.path()).unwrap();
        assert!(!store.is_restore_pending());
        assert_eq!(store.announce_last(), 100 + RESTORE_JUMP + 1);
        assert_eq!(
            store.next_announce_counter().unwrap(),
            100 + RESTORE_JUMP + 2
        );
        // traffic_base persists: another new peer still starts past the jump.
        let b = peer(0xb2);
        assert_eq!(store.next_send_counter(&b).unwrap(), RESTORE_JUMP + 1);
        // The floor is set exactly once.
        assert!(matches!(
            store.set_restore_floor(50),
            Err(CounterError::FloorAlreadySet)
        ));
    }

    /// Layer 5 Wave 2 hardening (F2 review M1): while restore-pending
    /// NOTHING reaches disk — `shutdown`, `commit` and the batch commit
    /// refuse — so an orderly stop can never turn the state-absent case into
    /// a state-present file with `announce_last = 0` (whose next open would
    /// re-issue announce counter 1, i.e. old `msg_seq` epochs).
    #[test]
    fn restore_pending_writes_nothing_until_the_floor() {
        let tmp = TempDir::new("pending-no-write");
        let file = tmp.path().join(COUNTERS_FILE);
        let mut st = CounterStore::restore_pending(tmp.path()).unwrap();
        assert!(matches!(
            st.shutdown(),
            Err(CounterError::RestoreFloorRequired)
        ));
        assert!(matches!(
            st.commit(),
            Err(CounterError::RestoreFloorRequired)
        ));
        assert!(!file.exists(), "shutdown/commit wrote nothing");
        // traffic bookkeeping stays in memory; the batch commit refuses too
        st.set_batch_n(nz(2));
        let a = peer(0xc1);
        assert_eq!(st.observe_counter(&a, 5).unwrap(), Freshness::Fresh);
        assert!(matches!(
            st.observe_counter(&a, 6),
            Err(CounterError::RestoreFloorRequired)
        ));
        assert!(matches!(
            st.next_send_counter(&a),
            Err(CounterError::RestoreFloorRequired)
        ));
        assert!(!file.exists(), "the batch commit wrote nothing");
        drop(st);
        // the next start still sees the state-absent case: the floor can
        // still be set, and nothing re-issues counter 1
        assert!(matches!(
            CounterStore::open(tmp.path()),
            Err(CounterError::NotFound)
        ));
        let mut again = CounterStore::restore_pending(tmp.path()).unwrap();
        assert!(again.is_restore_pending());
        assert!(matches!(
            again.next_announce_counter(),
            Err(CounterError::RestoreFloorRequired)
        ));
        again.set_restore_floor(10).unwrap();
        again.shutdown().unwrap();
        let mut reopened = CounterStore::open(tmp.path()).unwrap();
        assert!(!reopened.is_restore_pending());
        assert_eq!(
            reopened.next_announce_counter().unwrap(),
            10 + RESTORE_JUMP + 1
        );
    }

    #[test]
    fn restore_floor_zero_only_for_never_deployed() {
        let tmp = TempDir::new("floor0");
        let mut store = CounterStore::restore_pending(tmp.path()).unwrap();
        store.set_restore_floor(0).unwrap();
        assert_eq!(store.announce_last(), RESTORE_JUMP);
        assert_eq!(store.next_announce_counter().unwrap(), RESTORE_JUMP + 1);
    }

    #[test]
    fn restore_floor_overflow_fails_closed() {
        let tmp = TempDir::new("floor-overflow");
        let mut store = CounterStore::restore_pending(tmp.path()).unwrap();
        // The floor is gossip/operator input — untrusted; the add is checked.
        assert!(matches!(
            store.set_restore_floor(u64::MAX),
            Err(CounterError::Overflow)
        ));
        // Still pending: no announce authorized.
        assert!(matches!(
            store.next_announce_counter(),
            Err(CounterError::RestoreFloorRequired)
        ));
    }

    // ------------------------------------------------------------------
    // §13/§12 — file hygiene: never-overwrite, fail-closed parse, 0600.
    // ------------------------------------------------------------------

    #[test]
    fn open_missing_create_twice_restore_over_existing() {
        let tmp = TempDir::new("triad");
        assert!(matches!(
            CounterStore::open(tmp.path()),
            Err(CounterError::NotFound)
        ));
        CounterStore::create(tmp.path()).unwrap();
        assert!(matches!(
            CounterStore::create(tmp.path()),
            Err(CounterError::AlreadyExists)
        ));
        assert!(matches!(
            CounterStore::restore_pending(tmp.path()),
            Err(CounterError::AlreadyExists)
        ));
    }

    #[test]
    fn corrupt_file_rejected_fail_closed() {
        let good = {
            let tmp = TempDir::new("corrupt-src");
            CounterStore::create(tmp.path()).unwrap();
            fs::read(tmp.path().join(COUNTERS_FILE)).unwrap()
        };
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", vec![]),
            ("truncated header", good[..HEADER_LEN - 1].to_vec()),
            ("bad magic", {
                let mut b = good.clone();
                b[0] = b'X';
                b
            }),
            ("unknown version", {
                let mut b = good.clone();
                b[4] = 0x02;
                b
            }),
            ("zero batch interval", {
                let mut b = good.clone();
                for x in &mut b[22..30] {
                    *x = 0;
                }
                b
            }),
            ("peer count over guard", {
                let mut b = good.clone();
                b[30..34].copy_from_slice(&(u32::MAX).to_le_bytes());
                b
            }),
            ("length mismatch (trailing garbage)", {
                let mut b = good.clone();
                b.push(0x00);
                b
            }),
        ];
        for (name, bytes) in cases {
            let tmp = TempDir::new(name);
            fs::write(tmp.path().join(COUNTERS_FILE), &bytes).unwrap();
            assert!(
                matches!(
                    CounterStore::open(tmp.path()),
                    Err(CounterError::Corrupt(_))
                ),
                "case {name} must be rejected as corrupt"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn counters_file_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("perms");
        CounterStore::create(tmp.path()).unwrap();
        let mode = std::fs::metadata(tmp.path().join(COUNTERS_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        // No temp file lingers after an atomic write.
        assert!(!tmp.path().join(format!("{COUNTERS_FILE}.tmp")).exists());
    }

    #[test]
    fn peer_guard_fails_closed() {
        let tmp = TempDir::new("toomany");
        let mut store = CounterStore::create(tmp.path()).unwrap();
        // Distinct NodeIds from a counter pattern in the first two bytes.
        for i in 0..MAX_COUNTER_PEERS {
            let mut b = [0u8; 32];
            b[0..2].copy_from_slice(&(i as u16).to_le_bytes());
            b[31] = 0xff;
            store.next_send_counter(&NodeId::from(b)).unwrap();
        }
        let mut b = [0u8; 32];
        b[31] = 0xaa;
        assert!(matches!(
            store.next_send_counter(&NodeId::from(b)),
            Err(CounterError::TooManyPeers)
        ));
    }
    // ------------------------------------------------------------------
    // L5 amendment A11 — observe_counter: verdict, never rejection.
    // ------------------------------------------------------------------

    #[test]
    fn observe_counter_mirrors_on_receive_without_rejecting() {
        // Twin stores fed the same counters: observe_counter's verdict is
        // Fresh exactly where on_receive accepts, Stale exactly where it
        // rejects, and the windows stay identical after every step.
        let (ta, tb) = (TempDir::new("obs-a"), TempDir::new("obs-b"));
        let mut obs = CounterStore::create(ta.path()).unwrap();
        let mut rcv = CounterStore::create(tb.path()).unwrap();
        let a = peer(0xc1);
        for c in [1u64, 1, 3, 2, 2, 40, 8, 9, 9, 41, 0, 1000, 700, 999, 999] {
            let verdict = obs.observe_counter(&a, c).unwrap();
            let accepted = rcv.on_receive(&a, c);
            match verdict {
                Freshness::Fresh => assert!(accepted.is_ok(), "counter {c}"),
                Freshness::Stale => assert!(
                    matches!(accepted, Err(CounterError::Window(_))),
                    "counter {c}"
                ),
            }
            assert_eq!(
                obs.peer_traffic(&a).unwrap().receive_window(),
                rcv.peer_traffic(&a).unwrap().receive_window(),
                "window parity after {c}"
            );
        }
    }

    #[test]
    fn observe_counter_custody_late_arrival_is_stale_not_an_error() {
        // L5 §4: a custody item can arrive hundreds of counters behind a
        // packet that took the direct path — reported, never rejected.
        let tmp = TempDir::new("obs-late");
        let mut store = CounterStore::create(tmp.path()).unwrap();
        let a = peer(0xc2);
        assert_eq!(store.observe_counter(&a, 1000).unwrap(), Freshness::Fresh);
        let before = store.peer_traffic(&a).unwrap();
        assert_eq!(store.observe_counter(&a, 700).unwrap(), Freshness::Stale);
        assert_eq!(store.observe_counter(&a, 1000).unwrap(), Freshness::Stale);
        assert_eq!(store.peer_traffic(&a).unwrap(), before, "no state change");
        // An unseen slot inside the window is still fresh.
        assert_eq!(store.observe_counter(&a, 999).unwrap(), Freshness::Fresh);
        let w = store.peer_traffic(&a).unwrap().receive_window();
        assert_eq!((w.high(), w.bitmap()), (1000, 0b11));
        // A first counter from an unknown peer is always fresh (empty window).
        assert_eq!(
            store.observe_counter(&peer(0xc3), 0).unwrap(),
            Freshness::Fresh
        );
    }

    #[test]
    fn observe_counter_stale_touches_neither_disk_flag_nor_batch_tick() {
        let tmp = TempDir::new("obs-nostate");
        let path = tmp.path().join(COUNTERS_FILE);
        let a = peer(0xc4);
        let mut store = CounterStore::create(tmp.path()).unwrap();
        store.set_batch_n(nz(2));
        assert_eq!(store.observe_counter(&a, 100).unwrap(), Freshness::Fresh);
        store.shutdown().unwrap(); // flag CLEAN, batch tick reset
        let clean = fs::read(&path).unwrap();
        assert_eq!(clean[5], CLEAN_SHUTDOWN);
        // Stale observations: the file is not rewritten (still CLEAN — a
        // crash now is correctly a clean state) and no batch tick accrues.
        for _ in 0..5 {
            assert_eq!(store.observe_counter(&a, 100).unwrap(), Freshness::Stale);
            assert_eq!(store.observe_counter(&a, 50).unwrap(), Freshness::Stale);
        }
        assert_eq!(fs::read(&path).unwrap(), clean);
        // The first fresh one marks the file running, exactly as on_receive.
        assert_eq!(store.observe_counter(&a, 101).unwrap(), Freshness::Fresh);
        assert_eq!(fs::read(&path).unwrap()[5], DIRTY_RUNNING);
        // One fresh tick so far (N = 2): the 2nd fresh one batch-commits.
        let persisted = |p: &Path| parse_file(&fs::read(p).unwrap()).unwrap().peers[&a];
        assert_eq!(persisted(&path).window.high(), 100);
        assert_eq!(store.observe_counter(&a, 102).unwrap(), Freshness::Fresh);
        assert_eq!(persisted(&path).window.high(), 102);
    }

    #[test]
    fn observe_counter_peer_guard_is_a_store_error_not_a_verdict() {
        let tmp = TempDir::new("obs-guard");
        let mut store = CounterStore::create(tmp.path()).unwrap();
        for i in 0..MAX_COUNTER_PEERS {
            let mut b = [0u8; 32];
            b[0..2].copy_from_slice(&(i as u16).to_le_bytes());
            b[31] = 0xee;
            store.observe_counter(&NodeId::from(b), 1).unwrap();
        }
        assert!(matches!(
            store.observe_counter(&peer(0x01), 1),
            Err(CounterError::TooManyPeers)
        ));
    }

    // ------------------------------------------------------------------
    // L5 amendment A3 — next_announce_counter as the msg_seq epoch source.
    // ------------------------------------------------------------------

    #[test]
    fn epoch_source_is_fresh_and_durable_across_restarts() {
        let tmp = TempDir::new("epoch");
        let mut store = CounterStore::create(tmp.path()).unwrap();
        let e1 = store.next_announce_counter().unwrap();
        assert_eq!(store.announce_last(), e1);
        // Unclean stop: the minted epoch was already durable.
        drop(store);
        let mut store = CounterStore::open(tmp.path()).unwrap();
        assert_eq!(store.announce_last(), e1);
        let e2 = store.next_announce_counter().unwrap();
        assert!(e2 > e1);
        // Clean stop: announce_last is what L5 compares at the next open.
        store.shutdown().unwrap();
        let mut store = CounterStore::open(tmp.path()).unwrap();
        assert_eq!(store.announce_last(), e2);
        assert!(store.next_announce_counter().unwrap() > e2);
    }

    #[test]
    fn epoch_source_refuses_while_restore_pending_and_restores_never_collide() {
        // First words-only restore: nothing may be sealed until the floor
        // commits — the epoch source refuses and announce_last stays put.
        let t1 = TempDir::new("epoch-r1");
        let mut r1 = CounterStore::restore_pending(t1.path()).unwrap();
        for _ in 0..3 {
            assert!(matches!(
                r1.next_announce_counter(),
                Err(CounterError::RestoreFloorRequired)
            ));
        }
        assert_eq!(r1.announce_last(), 0);
        assert!(!t1.path().join(COUNTERS_FILE).exists(), "nothing committed");
        r1.set_restore_floor(500).unwrap();
        let first_epoch = r1.next_announce_counter().unwrap();
        assert_eq!(first_epoch, 500 + RESTORE_JUMP + 1);
        let last_of_r1 = r1.next_announce_counter().unwrap();

        // A second words-only restore whose floor is learned from the first
        // run's announces (the §8.4 gossip floor) mints strictly above every
        // epoch the first restore ever used (L2 amendment A3).
        let t2 = TempDir::new("epoch-r2");
        let mut r2 = CounterStore::restore_pending(t2.path()).unwrap();
        r2.set_restore_floor(last_of_r1).unwrap();
        let e = r2.next_announce_counter().unwrap();
        assert!(e > last_of_r1 && e > first_epoch);
    }

    /// Wave-3 reviewer regression (T8 finding): a peer first contacted fewer
    /// than N operations before an UNCLEAN reboot is absent from the persisted
    /// file; its send counter MUST still resume above every uncommitted
    /// emission (§6.5 "J ≥ N covers any uncommitted emission").
    #[test]
    fn unclean_reboot_covers_peers_absent_from_persisted_file() {
        let tmp = TempDir::new("unknown-peer-jump");
        let dir = tmp.0.clone();
        let peer = NodeId::from([0x42u8; 32]);
        let mut store = CounterStore::create(&dir).unwrap();
        let n = store.batch_n();
        // Three sends to a brand-new peer, no batch commit reached, no clean
        // shutdown: the peer never hits disk.
        let c1 = store.next_send_counter(&peer).unwrap();
        let c2 = store.next_send_counter(&peer).unwrap();
        let c3 = store.next_send_counter(&peer).unwrap();
        assert_eq!((c1, c2, c3), (1, 2, 3));
        drop(store); // simulated crash — no shutdown()

        let mut reopened = CounterStore::open(&dir).unwrap();
        assert!(
            reopened.peer_traffic(&peer).is_none(),
            "peer was never persisted"
        );
        let next = reopened.next_send_counter(&peer).unwrap();
        assert!(
            next > c3 && next > n,
            "first post-crash send ({next}) must exceed every uncommitted counter (≤{c3}) and the jump N={n}"
        );
    }

    // ------------------------------------------------------------------
    // L5 amendment A12 — the unclean-reboot verdict for observe_counter
    // (Layer 5 integrated review M1).
    // ------------------------------------------------------------------

    /// Persist a peer at receive high-water 10, observe 11..15 unpersisted,
    /// then crash (drop without shutdown) — the review's demonstration.
    fn a12_crashed_hub(tag: &str, m: &NodeId) -> TempDir {
        let tmp = TempDir::new(tag);
        let mut hub = CounterStore::create(tmp.path()).unwrap();
        for c in 1..=10u64 {
            assert_eq!(hub.observe_counter(m, c).unwrap(), Freshness::Fresh);
        }
        hub.commit().unwrap(); // persisted high-water = 10
        for c in 11..=15u64 {
            assert_eq!(hub.observe_counter(m, c).unwrap(), Freshness::Fresh);
        }
        drop(hub); // kill -9: no shutdown()
        tmp
    }

    /// The A12 gate (README §13.1): the review's demo, now Fresh.
    #[test]
    fn a12_unclean_open_keeps_a_live_peer_fresh() {
        let m = peer(0xb1);
        let tmp = a12_crashed_hub("a12-demo", &m);
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        let n = hub.batch_n();
        let w = u64::from(WINDOW_SIZE);
        assert_eq!(n, DEFAULT_BATCH_N);
        // The §6.5 jump itself is unchanged: high 10 + J, bitmap cleared.
        let jumped = hub.peer_traffic(&m).unwrap().receive_window();
        assert_eq!((jumped.high(), jumped.bitmap()), (10 + n, 0));
        assert_eq!(hub.unclean_floor(&m), Some(10));

        // The member's live counter continues at 16: Fresh (Stale before A12).
        assert_eq!(hub.observe_counter(&m, 16).unwrap(), Freshness::Fresh);
        // Recorded in memory only: the persisted window did not move.
        assert_eq!(hub.peer_traffic(&m).unwrap().receive_window(), jumped);
        // A counter already observed since the open: Stale.
        assert_eq!(hub.observe_counter(&m, 16).unwrap(), Freshness::Stale);
        // At or below the persisted high-water: Stale.
        assert_eq!(hub.observe_counter(&m, 10).unwrap(), Freshness::Stale);
        assert_eq!(hub.observe_counter(&m, 1).unwrap(), Freshness::Stale);
        // The stated residual: an unpersisted pre-crash counter (11..15),
        // replayed after the crash, is judged Fresh once.
        assert_eq!(hub.observe_counter(&m, 11).unwrap(), Freshness::Fresh);
        assert_eq!(hub.observe_counter(&m, 11).unwrap(), Freshness::Stale);
        // on_receive keeps §6.5's strict rejection of the gap, state untouched.
        assert!(matches!(
            hub.on_receive(&m, 17),
            Err(CounterError::Window(WindowReject::OutsideWindow))
        ));
        assert_eq!(hub.peer_traffic(&m).unwrap().receive_window(), jumped);

        // Every live counter through the jumped window's trailing edge is
        // Fresh; the persisted window still has not moved.
        for c in 17..=(10 + n - w) {
            assert_eq!(hub.observe_counter(&m, c).unwrap(), Freshness::Fresh, "{c}");
        }
        assert_eq!(hub.peer_traffic(&m).unwrap().receive_window(), jumped);
        // Inside the jumped window the §6.5 window records them as before.
        for c in (10 + n - w + 1)..=(10 + n) {
            assert_eq!(hub.observe_counter(&m, c).unwrap(), Freshness::Fresh, "{c}");
        }
        assert_eq!(
            hub.peer_traffic(&m).unwrap().receive_window().high(),
            10 + n
        );
        // Caught up with the jumped high-water: the floor is dropped.
        assert_eq!(hub.unclean_floor(&m), None);
        // Above persisted + J: Fresh, and the window advances.
        assert_eq!(
            hub.observe_counter(&m, 10 + n + 1).unwrap(),
            Freshness::Fresh
        );
        assert_eq!(
            hub.peer_traffic(&m).unwrap().receive_window().high(),
            10 + n + 1
        );
        // Behind the window with no floor: Stale, as A11 always was.
        assert_eq!(hub.observe_counter(&m, 20).unwrap(), Freshness::Stale);
    }

    #[test]
    fn a12_first_counter_above_the_jump_advances_the_window_and_drops_the_floor() {
        let m = peer(0xb2);
        let tmp = a12_crashed_hub("a12-above", &m);
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        let n = hub.batch_n();
        let c = 10 + n + 5;
        assert_eq!(hub.observe_counter(&m, c).unwrap(), Freshness::Fresh);
        let win = hub.peer_traffic(&m).unwrap().receive_window();
        assert_eq!((win.high(), win.bitmap()), (c, 1));
        assert_eq!(hub.unclean_floor(&m), None, "both windows agree");
        // The gap is now 32 or more behind the live counter: Stale.
        assert_eq!(hub.observe_counter(&m, 16).unwrap(), Freshness::Stale);
    }

    #[test]
    fn a12_counters_at_or_below_the_floor_stay_stale() {
        // A hole below the persisted high-water, filled after the commit:
        // the persisted window still shows it unseen, so only the floor
        // bound keeps that pre-crash packet's replay Stale.
        let tmp = TempDir::new("a12-floor");
        let m = peer(0xb9);
        {
            let mut hub = CounterStore::create(tmp.path()).unwrap();
            for c in (1..=10u64).filter(|&c| c != 5) {
                assert_eq!(hub.observe_counter(&m, c).unwrap(), Freshness::Fresh);
            }
            hub.commit().unwrap(); // persisted: high 10, slot 5 unseen
            assert_eq!(hub.observe_counter(&m, 5).unwrap(), Freshness::Fresh);
            drop(hub); // crash: 5 consumed, never persisted
        }
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        assert_eq!(hub.unclean_floor(&m), Some(10));
        assert_eq!(hub.observe_counter(&m, 5).unwrap(), Freshness::Stale);
        assert_eq!(hub.observe_counter(&m, 10).unwrap(), Freshness::Stale);
        assert_eq!(hub.observe_counter(&m, 11).unwrap(), Freshness::Fresh);
        assert_eq!(hub.observe_counter(&m, 5).unwrap(), Freshness::Stale);
    }

    #[test]
    fn a12_clean_shutdown_applies_no_floor() {
        let tmp = TempDir::new("a12-clean");
        let m = peer(0xb3);
        {
            let mut hub = CounterStore::create(tmp.path()).unwrap();
            for c in 1..=15u64 {
                assert_eq!(hub.observe_counter(&m, c).unwrap(), Freshness::Fresh);
            }
            hub.shutdown().unwrap();
        }
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        assert_eq!(hub.unclean_floor(&m), None);
        assert_eq!(hub.peer_traffic(&m).unwrap().receive_window().high(), 15);
        assert_eq!(hub.observe_counter(&m, 16).unwrap(), Freshness::Fresh);
        // Behind the (unjumped) window: Stale, exactly as A11.
        assert_eq!(hub.observe_counter(&m, 1).unwrap(), Freshness::Stale);
    }

    #[test]
    fn a12_floor_survives_batch_commits_until_the_peer_catches_up() {
        // A busy hub: other peers' traffic batch-commits long before the
        // member's counters re-enter the jumped window. The floor outlives
        // the commit, and the file keeps the member's real high-water.
        let m = peer(0xb4);
        let other = peer(0xb5);
        let tmp = a12_crashed_hub("a12-commit", &m);
        let path = tmp.path().join(COUNTERS_FILE);
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        let n = hub.batch_n();
        for c in 1..=(2 * n) {
            assert_eq!(hub.observe_counter(&other, c).unwrap(), Freshness::Fresh);
        }
        let on_disk = parse_file(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            on_disk.peers[&other].window.high(),
            2 * n,
            "batch-committed"
        );
        assert_eq!(on_disk.peers[&m].window.high(), 10, "never the jumped one");
        assert_eq!(hub.unclean_floor(&m), Some(10));
        // A fresh gap verdict is in the file before it is given; a stale one
        // writes nothing.
        for c in 16..=40u64 {
            assert_eq!(hub.observe_counter(&m, c).unwrap(), Freshness::Fresh);
            let on_disk = parse_file(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(on_disk.peers[&m].window.high(), c);
        }
        let before = fs::read(&path).unwrap();
        assert_eq!(hub.observe_counter(&m, 40).unwrap(), Freshness::Stale);
        assert_eq!(hub.observe_counter(&m, 10).unwrap(), Freshness::Stale);
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a12_a_jump_within_the_window_is_not_written_either() {
        // J ≤ 32 keeps every counter above the persisted high-water inside
        // the jumped window, so there is no gap; two jumps on top of each
        // other would still leave the live peer behind.
        let tmp = TempDir::new("a12-small");
        let m = peer(0xb7);
        {
            let mut hub = CounterStore::create(tmp.path()).unwrap();
            hub.set_batch_n(nz(u64::from(WINDOW_SIZE)));
            for c in 1..=10u64 {
                hub.observe_counter(&m, c).unwrap();
            }
            hub.commit().unwrap();
        }
        drop(CounterStore::open(tmp.path()).unwrap());
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        assert_eq!(hub.unclean_floor(&m), Some(10));
        assert_eq!(hub.observe_counter(&m, 11).unwrap(), Freshness::Fresh);
        assert_eq!(hub.observe_counter(&m, 10).unwrap(), Freshness::Stale);
    }

    #[test]
    fn a12_on_receive_feeds_the_floor_so_no_counter_is_fresh_twice() {
        // A caller mixing on_receive and observe_counter: a counter the
        // window accepted through on_receive must never come back Fresh
        // through the floor after the window has slid past it.
        let m = peer(0xb8);
        let tmp = a12_crashed_hub("a12-mixed", &m);
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        let n = hub.batch_n();
        hub.on_receive(&m, 10 + n - 4).unwrap(); // inside the jumped window
        assert_eq!(hub.unclean_floor(&m), Some(10), "not caught up yet");
        hub.on_receive(&m, 10 + n + 40).unwrap(); // past it: caught up
        assert_eq!(hub.unclean_floor(&m), None);
        assert_eq!(
            hub.observe_counter(&m, 10 + n - 4).unwrap(),
            Freshness::Stale
        );
    }

    // ------------------------------------------------------------------
    // A12 over repeated cuts (README §13.1, note of 2026-12-24).
    // ------------------------------------------------------------------

    /// Two power cuts and more in a row, no traffic between: one jump from
    /// the real high-water, never a second on top, and the live peer's next
    /// counter is Fresh.
    #[test]
    fn a12_any_number_of_cuts_is_one_jump_from_the_real_high_water() {
        for cuts in [1, 2, 3, 10] {
            let m = peer(0xd1);
            let tmp = a12_crashed_hub("a12-cuts", &m);
            for _ in 1..cuts {
                drop(CounterStore::open(tmp.path()).unwrap());
            }
            let mut hub = CounterStore::open(tmp.path()).unwrap();
            assert_eq!(hub.unclean_floor(&m), Some(10), "{cuts} cuts");
            assert_eq!(
                hub.peer_traffic(&m).unwrap().receive_window().high(),
                10 + hub.batch_n()
            );
            assert_eq!(hub.observe_counter(&m, 16).unwrap(), Freshness::Fresh);
            // Durable at once: the next cut cannot make it fresh again.
            drop(hub);
            let mut hub = CounterStore::open(tmp.path()).unwrap();
            assert_eq!(hub.observe_counter(&m, 16).unwrap(), Freshness::Stale);
            assert_eq!(hub.observe_counter(&m, 17).unwrap(), Freshness::Fresh);
        }
    }

    /// A clean stop while a floor is live writes the un-jumped window, so it
    /// must not read as clean: the strict path would take a pre-cut packet.
    #[test]
    fn a12_a_clean_stop_with_a_live_floor_carries_it_to_the_next_open() {
        let m = peer(0xd2);
        let tmp = a12_crashed_hub("a12-stop", &m);
        CounterStore::open(tmp.path()).unwrap().shutdown().unwrap();
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        // 11..15 were accepted before the cut and never committed.
        for c in 11..=15u64 {
            assert!(hub.on_receive(&m, c).is_err(), "{c} taken twice");
        }
        assert_eq!(hub.observe_counter(&m, 16).unwrap(), Freshness::Fresh);
        // Caught up: the floor goes, and a clean stop is clean again.
        let caught_up = 16 + hub.batch_n();
        hub.on_receive(&m, caught_up).unwrap();
        assert_eq!(hub.unclean_floor(&m), None);
        hub.shutdown().unwrap();
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        assert_eq!(hub.unclean_floor(&m), None);
        hub.on_receive(&m, caught_up + 1).unwrap();
    }

    /// One peer that stays silent after a cut keeps its floor, and costs the
    /// others nothing: an orderly stop skips no send counter, puts no floor
    /// on a peer that has none, and what that peer sends is batch-committed.
    #[test]
    fn a12_a_silent_peer_makes_no_later_stop_an_unclean_one() {
        let (m, quiet) = (peer(0xd4), peer(0xd5));
        let tmp = a12_crashed_hub("a12-quiet", &quiet);
        let path = tmp.path().join(COUNTERS_FILE);
        let (mut sent, mut c) = (0, 0);
        for run in 0..5 {
            let mut hub = CounterStore::open(tmp.path()).unwrap();
            assert_eq!(hub.unclean_floor(&quiet), Some(10), "run {run}");
            let base = hub.traffic_base();
            assert_eq!(base, hub.batch_n(), "one jump, for the one cut");
            assert_eq!(hub.unclean_floor(&m), None, "run {run}");
            let next = hub.next_send_counter(&m).unwrap();
            assert_eq!(next, if run == 0 { base + 1 } else { sent + 1 });
            sent = next;
            hub.commit().unwrap();
            let before = fs::read(&path).unwrap();
            for _ in 0..20 {
                c += 1;
                assert_eq!(hub.observe_counter(&m, c).unwrap(), Freshness::Fresh);
            }
            assert_eq!(fs::read(&path).unwrap(), before, "a write per packet");
            // What the cut lost stays refused by the strict path.
            for lost in 11..=15u64 {
                assert!(hub.on_receive(&quiet, lost).is_err(), "{lost} taken twice");
            }
            hub.shutdown().unwrap();
            // To an older release the file reads as unclean, never as clean.
            assert_ne!(fs::read(&path).unwrap()[5], CLEAN_SHUTDOWN);
        }
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        assert_eq!(hub.observe_counter(&quiet, 10).unwrap(), Freshness::Stale);
        assert_eq!(hub.observe_counter(&quiet, 16).unwrap(), Freshness::Fresh);
    }

    /// A floor lasts one jump of the peer's counters, however many orderly
    /// stops that takes: a peer of few packets a run is not committed packet
    /// by packet for good.
    #[test]
    fn a12_a_floor_ends_one_jump_after_the_cut_across_orderly_stops() {
        let m = peer(0xd6);
        let tmp = a12_crashed_hub("a12-few", &m);
        let path = tmp.path().join(COUNTERS_FILE);
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        let end = 10 + hub.batch_n();
        for c in 16..=end {
            assert!(hub.unclean_floor(&m).is_some(), "{c}: the jump is not over");
            assert_eq!(hub.peer_traffic(&m).unwrap().receive_window().high(), end);
            assert_eq!(hub.observe_counter(&m, c).unwrap(), Freshness::Fresh);
            if c % 20 == 0 {
                hub.shutdown().unwrap();
                hub = CounterStore::open(tmp.path()).unwrap();
                assert_eq!(hub.observe_counter(&m, c).unwrap(), Freshness::Stale);
                assert!(hub.on_receive(&m, c).is_err());
            }
        }
        assert_eq!(hub.unclean_floor(&m), None);
        let before = fs::read(&path).unwrap();
        assert_eq!(hub.observe_counter(&m, end + 1).unwrap(), Freshness::Fresh);
        assert_eq!(fs::read(&path).unwrap(), before, "still a write per packet");
        hub.shutdown().unwrap();
        assert_eq!(fs::read(&path).unwrap()[5], CLEAN_SHUTDOWN);
    }

    /// A store that goes on after a stop with a floor live is running again:
    /// a cut then jumps, or it would give out the same send counter twice.
    #[test]
    fn a12_an_emission_after_a_stop_with_a_live_floor_is_covered_by_the_jump() {
        let (m, quiet) = (peer(0xd7), peer(0xd8));
        let tmp = a12_crashed_hub("a12-goes-on", &quiet);
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        hub.shutdown().unwrap();
        let sent = hub.next_send_counter(&m).unwrap();
        drop(hub); // power cut
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        assert!(hub.next_send_counter(&m).unwrap() > sent, "reused");
    }

    /// The running mark that fails (a full disk) leaves the file reading as
    /// clean: the next emission must try it again, or a cut after it would
    /// open without the jump and give out the same send counter twice.
    #[test]
    fn a_failed_running_mark_is_tried_again_before_the_next_emission() {
        let tmp = TempDir::new("mark-fails");
        let m = peer(0xd3);
        let mut hub = CounterStore::create(tmp.path()).unwrap();
        let blocker = tmp.path().join(format!("{COUNTERS_FILE}.tmp"));
        fs::create_dir(&blocker).unwrap();
        assert!(hub.next_send_counter(&m).is_err());
        assert!(hub.on_receive(&m, 1).is_err());
        fs::remove_dir(&blocker).unwrap();
        let sent = hub.next_send_counter(&m).unwrap();
        drop(hub); // power cut
        let mut hub = CounterStore::open(tmp.path()).unwrap();
        assert!(hub.next_send_counter(&m).unwrap() > sent, "reused");
    }

    /// One peer of the model below: what it sent, and what the store took.
    #[derive(Default)]
    struct ModelPeer {
        sent: u64,
        in_flight: Vec<u64>,
        captured: Vec<u64>,
        /// Counters taken at least once, over the whole history.
        taken: std::collections::HashSet<u64>,
        taken_high: u64,
        /// Taken since the last open.
        this_run: std::collections::HashSet<u64>,
        /// Taken, and not in the file's window for this peer.
        unwritten: std::collections::HashSet<u64>,
        /// Taken, then lost by a cut before any write: §6.5's residual. Each
        /// may be taken once more.
        lost: std::collections::HashSet<u64>,
        last_send: u64,
        /// Where the jump of the last unclean open ends.
        jump_end: u64,
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            // splitmix64
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (z ^ (z >> 31)) % n
        }
    }

    struct Model {
        dir: TempDir,
        store: Option<CounterStore>,
        file: Vec<u8>,
        peers: Vec<ModelPeer>,
        trace: Vec<String>,
    }

    impl Model {
        fn new(n: u64) -> Self {
            let dir = TempDir::new("a12-model");
            let mut store = CounterStore::create(dir.path()).unwrap();
            store.set_batch_n(nz(n));
            store.commit().unwrap();
            let file = fs::read(dir.path().join(COUNTERS_FILE)).unwrap();
            Model {
                dir,
                store: Some(store),
                file,
                peers: (0..3).map(|_| ModelPeer::default()).collect(),
                trace: vec![format!("N={n}")],
            }
        }

        fn store(&mut self) -> &mut CounterStore {
            self.store.as_mut().unwrap()
        }

        fn id(p: usize) -> NodeId {
            peer(0xe0 + p as u8)
        }

        /// After every step: what the file records now, a cut cannot lose. It
        /// never holds a high-water above a counter really taken, is clean
        /// only with no floor live, and after an orderly stop names each one.
        fn settle(&mut self) {
            let now = fs::read(self.dir.path().join(COUNTERS_FILE)).unwrap();
            if now == self.file {
                return;
            }
            self.file = now;
            let on_disk = parse_file(&self.file).unwrap();
            if on_disk.clean {
                let live = self.store().unclean_floors.len();
                assert_eq!(on_disk.floors.len(), live, "{:?}", self.trace);
                assert_eq!(self.file[5] == CLEAN_SHUTDOWN, live == 0);
            }
            for (i, p) in self.peers.iter_mut().enumerate() {
                let Some(t) = on_disk.peers.get(&Self::id(i)) else {
                    continue;
                };
                p.unwritten.retain(|&c| t.window.clone().offer(c).is_ok());
                assert!(
                    t.window.high <= p.taken_high,
                    "the file holds a jumped high-water {}: {:?}",
                    t.window.high,
                    self.trace
                );
            }
        }

        /// Offer counter `c` of peer `p`: strictly, or for a verdict.
        fn offer(&mut self, p: usize, c: u64, strict: bool) {
            let newest = c > self.peers[p].taken_high;
            self.trace
                .push(format!("{p}:{c}{}", if strict { "!" } else { "" }));
            let id = Self::id(p);
            let floored = self.store().unclean_floor(&id).is_some();
            let took = if strict {
                match self.store().on_receive(&id, c) {
                    Ok(()) => true,
                    Err(CounterError::Window(_)) => false,
                    Err(e) => panic!("{e}"),
                }
            } else {
                self.store().observe_counter(&id, c).unwrap() == Freshness::Fresh
            };
            if !took {
                // (c) a counter above all others is always fresh; the strict
                // path may refuse it only below an unclean open's jump.
                assert!(
                    !newest || (strict && floored),
                    "a live counter refused: {:?}",
                    self.trace
                );
                return;
            }
            let m = &mut self.peers[p];
            assert!(m.this_run.insert(c), "twice in one run: {:?}", self.trace);
            if !m.taken.insert(c) {
                // (a), (b) taken again: only what a cut lost, and only once.
                assert!(m.lost.remove(&c), "taken again: {:?}", self.trace);
            }
            m.taken_high = m.taken_high.max(c);
            m.unwritten.insert(c);
            self.settle();
            // Under a floor `c` may be one a cut lost: in the file at once, or
            // the next cut would let it be taken a third time.
            assert!(
                !floored || !self.peers[p].unwritten.contains(&c),
                "taken under a floor and not written: {:?}",
                self.trace
            );
        }

        fn send(&mut self, p: usize) {
            self.trace.push(format!("{p}:send"));
            let id = Self::id(p);
            let c = self.store().next_send_counter(&id).unwrap();
            let m = &mut self.peers[p];
            assert!(c > m.last_send, "send counter reused: {:?}", self.trace);
            m.last_send = c;
            self.settle();
        }

        /// The process goes (cut, or clean stop) and comes back.
        fn restart(&mut self, clean: bool) {
            self.trace.push(if clean { "stop" } else { "cut" }.into());
            if clean {
                self.store().shutdown().unwrap();
            }
            self.settle();
            let lost: usize = self.peers.iter().map(|p| p.unwritten.len()).sum();
            let n = self.store().batch_n();
            assert!((lost as u64) < n, "{lost} packets lost: {:?}", self.trace);
            assert!(!clean || lost == 0, "a clean stop lost {lost}");
            self.store = None;
            for p in &mut self.peers {
                p.this_run.clear();
                p.lost.extend(p.unwritten.drain());
            }
            let was = parse_file(&self.file).unwrap();
            let store = CounterStore::open(self.dir.path()).unwrap();
            // (e) an orderly stop skips no send counter, and a floor ends one
            // jump after the cut it is from, whatever stops come between.
            assert!(!was.clean || store.traffic_base == was.traffic_base);
            for (i, p) in self.peers.iter_mut().enumerate() {
                let id = Self::id(i);
                let (Some(then), Some(now)) = (was.peers.get(&id), store.peers.get(&id)) else {
                    continue;
                };
                if was.clean {
                    assert_eq!(now.send_last, then.send_last, "{:?}", self.trace);
                } else {
                    p.jump_end = then.window.high + n;
                }
                if store.unclean_floor(&id).is_some() {
                    assert_eq!(now.window.high, p.jump_end, "{:?}", self.trace);
                }
            }
            self.store = Some(store);
            self.settle();
        }

        fn step(&mut self, rng: &mut Rng) {
            let p = rng.below(3) as usize;
            let strict = rng.below(3) == 0;
            match rng.below(20) {
                // The peer sends 1 to 40; some are lost, some come late.
                0..=8 => {
                    for _ in 0..=rng.below(40) {
                        self.peers[p].sent += 1;
                        let c = self.peers[p].sent;
                        self.peers[p].captured.push(c);
                        match rng.below(12) {
                            0 => {}
                            1 => self.peers[p].in_flight.push(c),
                            _ => self.offer(p, c, strict),
                        }
                    }
                }
                9 => {
                    for c in std::mem::take(&mut self.peers[p].in_flight) {
                        self.offer(p, c, strict);
                    }
                }
                // Replays, mostly of the newest packets.
                10..=12 => {
                    for _ in 0..=rng.below(80) {
                        let len = self.peers[p].captured.len() as u64;
                        if len > 0 {
                            let reach = 1 + rng.below(200);
                            let back = 1 + rng.below(len.min(reach));
                            let c = self.peers[p].captured[(len - back) as usize];
                            self.offer(p, c, strict);
                        }
                    }
                }
                13 => (0..=rng.below(70)).for_each(|_| self.send(p)),
                14 => {
                    self.trace.push("commit".into());
                    self.store().commit().unwrap();
                    self.settle();
                }
                15 => {
                    self.trace.push("announce".into());
                    self.store().next_announce_counter().unwrap();
                    self.settle();
                }
                16 | 17 => (0..=rng.below(3)).for_each(|_| self.restart(false)),
                18 => self.restart(true),
                // A stop that is not followed by an exit: the store goes on.
                _ => {
                    self.trace.push("shutdown".into());
                    self.store().shutdown().unwrap();
                    self.settle();
                }
            }
        }
    }

    /// Random walks over {accept, replay, send, batch commit, cut, open,
    /// clean stop}, both receive paths mixed. In every order: (a) `on_receive`
    /// and (b) `observe_counter` take a counter again only if a cut lost it
    /// before any write (§6.5's residual, < N packets a cut) and then once;
    /// (c) a live peer's next counter is fresh; (d) no send counter is reused;
    /// (e) an orderly stop costs no jump and lengthens no floor.
    #[test]
    fn a12_model_no_order_of_cuts_and_stops_widens_the_replay_residual() {
        for seed in 0..12u64 {
            let mut rng = Rng(seed);
            let mut model = Model::new([64, 64, 32, 7][(seed % 4) as usize]);
            for _ in 0..40 {
                model.step(&mut rng);
            }
        }
    }

    // ------------------------------------------------------------------
    // Strangers (Layer 5 §7.2 (3)): no record for them, room for the rest.
    // ------------------------------------------------------------------

    /// One of the many a full table is made of.
    fn minted(i: usize) -> NodeId {
        let mut b = [0x5a; 32];
        b[..8].copy_from_slice(&(i as u64).to_le_bytes());
        NodeId::from(b)
    }

    fn keep(peers: &[NodeId]) -> HashSet<NodeId> {
        peers.iter().copied().collect()
    }

    #[test]
    fn a_stranger_gets_no_record_and_a_peer_with_one_is_judged_by_it() {
        let tmp = TempDir::new("stranger");
        let mut s = CounterStore::create(tmp.path()).unwrap();
        for i in 0..2 * MAX_COUNTER_PEERS {
            assert_eq!(s.observe_stranger(&minted(i), 7).unwrap(), Freshness::Fresh);
        }
        assert_eq!(s.peer_count(), 0);
        let a = peer(0xa1);
        assert_eq!(s.received_high(&a), None);
        s.observe_counter(&a, 7).unwrap();
        assert_eq!(s.observe_stranger(&a, 7).unwrap(), Freshness::Stale);
        assert_eq!(s.observe_stranger(&a, 8).unwrap(), Freshness::Fresh);
        assert_eq!(s.observe_stranger(&a, 8).unwrap(), Freshness::Stale);
        assert_eq!(s.received_high(&a), Some(8));
        s.commit().unwrap();
        drop(s);
        // the high-water has no jump in it, whatever the window took
        let s = CounterStore::open(tmp.path()).unwrap();
        assert!(s.peer_traffic(&a).unwrap().receive_window().high() > 8);
        assert_eq!(s.received_high(&a), Some(8));
    }

    /// What a peer sent while it was a stranger left no record; none of it is
    /// fresh once the peer is known: not after a cut, and not if this node
    /// had sent to the peer first and was cut then.
    #[test]
    fn nothing_below_the_first_counter_of_a_known_peer_is_fresh() {
        for (sent, first) in [(false, 5), (true, 5), (true, 40), (true, 90)] {
            let tmp = TempDir::new("first");
            let mut s = CounterStore::create(tmp.path()).unwrap();
            let a = peer(0xa2);
            for c in 1..first {
                assert_eq!(s.observe_stranger(&a, c).unwrap(), Freshness::Fresh);
            }
            if sent {
                s.next_send_counter(&a).unwrap();
                s.commit().unwrap();
                s = CounterStore::open(tmp.path()).unwrap();
            }
            assert_eq!(s.observe_known(&a, first).unwrap(), Freshness::Fresh);
            s = CounterStore::open(tmp.path()).unwrap(); // cut
            for c in (1..=first).chain((1..=first).rev()) {
                let was = s.observe_known(&a, c).unwrap();
                assert_eq!(was, Freshness::Stale, "{c} of {first}, sent {sent}");
            }
            // What comes after it is judged as ever, in any order.
            for c in [first + 1, first + 4, first + 3, first + 9, first + 40] {
                assert_eq!(s.observe_known(&a, c).unwrap(), Freshness::Fresh, "{c}");
                assert_eq!(s.observe_known(&a, c).unwrap(), Freshness::Stale, "{c}");
            }
        }
    }

    /// The same where the first counter is taken in an unusual way: after a cut
    /// and an orderly stop, while the peer was a stranger once more, and by a
    /// disk that would not commit it.
    #[test]
    fn nothing_below_the_first_counter_is_fresh_on_the_rare_paths() {
        for way in ["cut, then stopped", "a stranger again", "not committed"] {
            let tmp = TempDir::new("rare");
            let mut s = CounterStore::create(tmp.path()).unwrap();
            let a = peer(0xa2);
            s.next_send_counter(&a).unwrap();
            s.commit().unwrap();
            match way {
                "cut, then stopped" => {
                    s = CounterStore::open(tmp.path()).unwrap();
                    s.shutdown().unwrap();
                    s = CounterStore::open(tmp.path()).unwrap();
                    assert_eq!(s.received_high(&a), None);
                    assert_eq!(s.observe_known(&a, 5).unwrap(), Freshness::Fresh);
                }
                "a stranger again" => {
                    assert_eq!(s.observe_stranger(&a, 5).unwrap(), Freshness::Fresh);
                }
                _ => {
                    s.set_batch_n(nz(1));
                    std::fs::remove_dir_all(tmp.path()).unwrap();
                    assert!(s.observe_known(&a, 5).is_err());
                    std::fs::create_dir_all(tmp.path()).unwrap();
                }
            }
            for c in 1..=5 {
                let was = s.observe_known(&a, c).unwrap();
                assert_eq!(was, Freshness::Stale, "{way}: {c}");
            }
            assert_eq!(s.observe_known(&a, 6).unwrap(), Freshness::Fresh, "{way}");
        }
    }

    /// A file filled before the fix, by packets taken or by answers sent: once
    /// the kept peers are named, every other record goes, no send counter is
    /// used again, and there is room for new peers.
    #[test]
    fn a_full_table_drops_every_record_that_is_not_kept() {
        for (clean, answered) in [(true, false), (true, true), (false, false), (false, true)] {
            let tmp = TempDir::new("full");
            let (kept, sent, new) = (peer(0xb1), peer(0xb2), peer(0xb3));
            let mut s = CounterStore::create(tmp.path()).unwrap();
            s.observe_counter(&kept, 5).unwrap();
            assert_eq!(s.next_send_counter(&kept).unwrap(), 1);
            for want in 1..=40 {
                assert_eq!(s.next_send_counter(&sent).unwrap(), want);
            }
            for i in 0..MAX_COUNTER_PEERS - 2 {
                s.observe_counter(&minted(i), 1).unwrap();
                if answered {
                    s.next_send_counter(&minted(i)).unwrap();
                }
            }
            if clean {
                s.shutdown().unwrap();
            } else {
                s.commit().unwrap();
            }
            drop(s);
            let mut s = CounterStore::open(tmp.path()).unwrap();
            assert_eq!(s.peer_count(), MAX_COUNTER_PEERS);
            // nothing is dropped before the host says what stays
            assert!(matches!(
                s.next_send_counter(&new),
                Err(CounterError::TooManyPeers)
            ));
            let next = s.peer_traffic(&kept).unwrap().send_last() + 1;
            s.keep_peers(keep(&[kept]));
            assert_eq!(s.peer_count(), 1);
            assert_eq!(s.observe_counter(&kept, 5).unwrap(), Freshness::Stale);
            assert_eq!(s.next_send_counter(&kept).unwrap(), next, "not moved");
            assert!(s.next_send_counter(&sent).unwrap() > 40);
            assert!(s.next_send_counter(&new).unwrap() > 40);
            // Full again: room is made when it is needed.
            for i in 0..3 * MAX_COUNTER_PEERS {
                s.observe_counter(&minted(i), 1).unwrap();
            }
            assert!(s.peer_count() <= MAX_COUNTER_PEERS);
            assert!(s.peer_traffic(&kept).is_some());
        }
    }

    /// Only a table full of kept peers refuses a new one.
    #[test]
    fn a_table_full_of_kept_peers_fails_closed() {
        let tmp = TempDir::new("kept");
        let mut s = CounterStore::create(tmp.path()).unwrap();
        let ids: Vec<NodeId> = (0..MAX_COUNTER_PEERS).map(minted).collect();
        s.keep_peers(keep(&ids));
        for id in &ids {
            s.observe_counter(id, 1).unwrap();
        }
        assert!(matches!(
            s.observe_counter(&peer(0xb4), 1),
            Err(CounterError::TooManyPeers)
        ));
        s.keep_peers(keep(&ids[1..]));
        assert_eq!(s.peer_count(), MAX_COUNTER_PEERS - 1);
        s.observe_counter(&peer(0xb4), 1).unwrap();
    }

    /// A cut right after room was made, or a disk that would not take it.
    #[test]
    fn room_is_made_on_disk_before_a_counter_comes_from_it() {
        let tmp = TempDir::new("room");
        let (sent, new) = (peer(0xb2), peer(0xb3));
        let mut s = CounterStore::create(tmp.path()).unwrap();
        for _ in 0..500 {
            s.next_send_counter(&sent).unwrap();
        }
        for i in 0..MAX_COUNTER_PEERS - 1 {
            s.observe_counter(&minted(i), 1).unwrap();
        }
        s.keep_peers(HashSet::new());
        assert_eq!((s.peer_count(), s.traffic_base()), (0, 500));
        let first = s.next_send_counter(&new).unwrap();
        assert_eq!(first, 501);
        drop(s); // cut: less than a batch since
        let mut s = CounterStore::open(tmp.path()).unwrap();
        assert!(s.next_send_counter(&new).unwrap() > first);
        assert!(s.next_send_counter(&sent).unwrap() > 500);

        for i in 0..MAX_COUNTER_PEERS - 2 {
            s.observe_counter(&minted(i), 1).unwrap();
        }
        let base = s.traffic_base();
        std::fs::remove_dir_all(tmp.path()).unwrap();
        s.keep_peers(HashSet::new());
        let full = (MAX_COUNTER_PEERS, base);
        assert_eq!((s.peer_count(), s.traffic_base()), full, "as it was");
        assert!(s.next_send_counter(&peer(0xb4)).is_err());
        assert_eq!((s.peer_count(), s.traffic_base()), full);
        std::fs::create_dir_all(tmp.path()).unwrap();
        s.next_send_counter(&peer(0xb4)).unwrap();
        assert_eq!(s.peer_count(), 1);
    }

    /// No order of sends, answers to strangers, dropped records, stops and
    /// cuts gives a peer a counter it was given before, or a lower one.
    #[test]
    fn a_dropped_record_never_brings_a_send_counter_back() {
        for seed in 0..60u64 {
            let mut rng = Rng(seed);
            let tmp = TempDir::new("reuse");
            let mut s = CounterStore::create(tmp.path()).unwrap();
            s.set_batch_n(nz(1 + rng.below(8)));
            s.commit().unwrap();
            let mut last = [0u64; 6];
            for step in 0..600 {
                let p = rng.below(6) as usize;
                let id = peer(0xc0 + p as u8);
                match rng.below(12) {
                    0..=2 => {
                        let c = s.next_send_counter(&id).unwrap();
                        assert!(c > last[p], "seed {seed} step {step}: {c}");
                        last[p] = c;
                    }
                    3..=6 => {
                        let had = s.peer_traffic(&id).is_some();
                        let c = s.next_stranger_counter(&id).unwrap();
                        assert!(c > last[p], "seed {seed} step {step}: {c}");
                        last[p] = c;
                        assert_eq!(s.peer_traffic(&id).is_some(), had);
                    }
                    7 | 8 => {
                        let c = rng.below(1000);
                        let _ = s.observe_counter(&id, c).unwrap();
                    }
                    9 | 10 => {
                        let had = s.peer_traffic(&peer(0xc0));
                        s.keep = Some(keep(&[peer(0xc0)]));
                        s.make_room().unwrap();
                        assert_eq!(s.peer_traffic(&peer(0xc0)), had);
                        assert_eq!(s.peer_count(), usize::from(had.is_some()));
                    }
                    _ => {
                        if rng.below(2) == 0 {
                            s.shutdown().unwrap();
                        }
                        drop(s);
                        s = CounterStore::open(tmp.path()).unwrap();
                    }
                }
            }
        }
    }
}
