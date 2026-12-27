//! Layer 7 §5.9, §6.1, §6.2 (rows P1, D11): the carrier on the forwarder.
//!
//! **The contract (§6.1).** A carrier moves opaque sealed hub-to-hub frames (the same
//! `CUSTODY_PUT` and `CUSTODY_ACK` packets a pair exchanges on `tcp-lan`) between two paired hubs,
//! batched in custody order, never one message per fragment; it declares `max_frame`; it is not a
//! `Link` in v1; its accept is a "posted" mark and only the far hub's `CUSTODY_ACK` commits;
//! before every flush it consults the consent record, the metered budget and the licensed-board
//! rule. In v1 it runs in-process behind the hand-off API (§5.9; §19 D12): [`HandOff`] over the
//! fabric's `forward_take`, `forward_done`, `carrier_inbound`, `forward_repost`, `forward_owed`
//! and `forward_unposted` (mesh111, row M4), whose [`CarrierFrame`] and [`ForwardDone`] this
//! module re-exports. Row P1 implements [`Carrier`] for ntfy in `ntfy.rs`.
//!
//! **The runtime (row D11).** [`CarrierRuntime`] is the daemon's [`relay::CarrierHook`] (it
//! replaces the no-op hook in `ApiState` ext at `relay::start`, [`install`]). It holds nothing
//! until [`relay::CarrierHook::reconfigure`] meets `gateway.enabled`, `carrier.kind = "ntfy"` with
//! a server, the `carrier_enable` consent owed now (`consent::holds`; a metered cap set or raised
//! owes a new one) and the hub role (§5.11); otherwise nothing is constructed: no socket, task,
//! thread, file write or netlink subscription. `reconfigure` runs after every settings write, also
//! a no-op one, and after a fabric settings write (the hub role): it compares what the switches ask for with what is built ([`BuildKey`]) and
//! builds, rebuilds or tears down only when they differ (cheap and idempotent). While built:
//!
//! - **The carrier bound** (§5.2, §6.1 item 3): `Fabric::set_carrier_max_frame(Some(3,068))`
//!   through `FabricHandle::fabric()` when built, `None` when torn down (no new handle method);
//!   the writes are serialised and each writes the state current when it runs.
//! - **One driver task** that waits on the debounced netlink subscription (row D4,
//!   `netwatch::Consumer::Carrier`; on a Termux hub whose bind failed, its coarse poll), the
//!   fabric's events, in 5B the held stream, the one-shot wait of a network change that came too
//!   soon after the last (`daemon/pace.rs`: anybody on the LAN can make one) and the one wake below.
//! - **A `Retry` is tried again (§5.9)**: while frames are owed to a pair whose last flush was
//!   answered `Retry`, one single-shot wake ([`Waits`]) after a back-off, 5 s doubling to 60 s
//!   for the held pair, 60 s doubling to 15 min in 5A and there never on a metered link; an
//!   answer that is not an ntfy server's grows the held pair's wait to 15 min too ([`Again`]).
//!   A 429's `Retry-After` is waited out (at most [`ntfy::RETRY_AFTER_MAX`]), by a `Forward`
//!   event and the Termux poll too (the event's first try then goes on the wake, on a metered link
//!   as well), and what a server writes on the 5B stream moves no wake. A flush that ends with nothing owed drops the wake, so a hub
//!   that owes nothing has no timer ([`RuntimeStats::waiting`]). The wake is no re-post:
//!   `forward_take` returns only what was never posted, answered `Retry` or re-armed.
//! - **5A (§3.1, §6.2 "5A flush")**: a flush on a debounced address or route change (the §3.2
//!   check is the flush's first drain: one request when nothing is owed), on
//!   `FabricEvent::Forward` for a `carrier` pair, on "Flush now", on the Termux poll. A flush is:
//!   drain (acks first, so acked rows are not posted again), post what `forward_take` returns (in
//!   custody order, batched; `forward_done` for each put), drain once (skipped when nothing was
//!   posted: nothing waits for an answer), stop. Between flushes there is no connection, request
//!   task or timer (the 5A agent keeps no idle connection, P1).
//! - **5B (§3.1, §6.2 "Held")**: the held stream on the one thread `111d-ntfy-5b` for the first
//!   whole `carrier` pair (one held stream per carrier, P1), plus one post per `Forward` event for
//!   it and one when the server accepts the stream (rows a server that was away refused); the
//!   stream's frames go to `carrier_inbound` and `forward_take` runs only at a drain
//!   boundary (the frames ready at once, mesh111's note). Refused on Termux (the settings run it
//!   as 5A there). Further `carrier` pairs run as 5A. Every connection the server accepts is a
//!   check (§3.2 (b): `record_check(Ok)`). Only a refused token ends the stream for good: any
//!   other answer that is not the server's is a drop, and an address change (paced), a settings
//!   write or a person's press buys a waiting stream one try at once ([`Hold::hurry`]). The pair is assigned
//!   under the flush lock and a new stream opens only once the thread of a dropped one has
//!   ended. A delivery the fabric did not take whole leaves the cursor at the last commit, and
//!   the stream is held again from there (C13). No hold while a refusal holds; past the metered
//!   cap the thread stops by itself (its byte limit is the budget left) and the hold is looked at
//!   again on the next event or settings write.
//! - **A corrected setting (§5.9)**: a carrier rebuilt from other settings runs one round at once,
//!   with a re-post when the server or the topic key is another one (what was posted went where
//!   nobody reads), and so does a settings write that lifts what refused a round (a metered cap,
//!   a refused token). A first build and a carrier switched off and on ask nothing before an
//!   event.
//! - **Re-posts (§5.9, C6)**: `Taken` is the fabric's in-memory posted mark; the row commits only
//!   on the far `CUSTODY_ACK` through `carrier_inbound`. Rule (1) is the fabric's own (it re-arms in
//!   `forward_take` after a verified far frame); this runtime asks `forward_repost` on (2) "Flush
//!   now", (3) a `since` miss and (5) a changed server or topic key (above); (4) after a restart
//!   the posted marks are gone with the process and the bound set at build raises the `Forward`
//!   events that post them once again. An ack `forward_take` returned is consumed on take and
//!   never posted twice (C7); one whose batch was answered `Retry` was not posted, and goes back
//!   to the fabric (`forward_unposted`), owed as the puts are.
//! - **Before every flush (§6.1 rule 6, §12)**, before each pair of a round, and before a 5B
//!   hold: the consent owed now, the metered budget ([`crate::daemon::relay::metered`]: carrier
//!   bytes both ways, as the sockets count them, in a rolling 24 h `CLOCK_BOOTTIME` window,
//!   persisted, plus the bytes moved and not yet saved; past the cap no flush, and a connection
//!   that reaches it stops there) and the licensed-board rule (no override; v1 has
//!   no sealed LoRa path, so the daemon's rule is structural and refuses nothing, a seam in
//!   [`RuntimeOptions::licensed`]).
//! - **A refused token (§5.9)**: a post answered 401 or 403 keeps its rows, is the `gateway` row's
//!   error, and no post follows until a settings write or a person's "Check now" or "Flush now"
//!   ([`Built::denied`]): a wrong token must not hammer the server. An address change still drains.
//! - **What it saves (§6.2, C13)**: the last id per inbound topic in `state/relay.json`, only after
//!   the fabric took every frame read (the cursors of topics no current pair reads removed), and
//!   the metered window, also after a refused round and at a teardown; one
//!   `relay::settings::update` per round that moved either, under the settings cell's write lock,
//!   then the routes' settings cell follows (`RelayCell::replace`). A round stops between its
//!   steps once the carrier is torn down.
//! - **The `gateway` row (§3.5)**: `record_check` after every check (a fixed sentence on a
//!   failure, never a URL, topic, token or server's words), `record_flush` after a flush that
//!   moved frames (a failed drain or a bare check is none); then `relay::changed()` (the `relay`
//!   frame).
//!
//! A frame from anyone but the pair fails `pair_mac` in the fabric, is dropped and counted there
//! (`counters.dropped`); a frame whose size no sealed packet has is dropped here and counted
//! ([`FabricHandOff::dropped`]); either way the drain's cursor moves past it.

pub mod ntfy;

pub use mesh111::fabric::{CarrierFrame, ForwardDone};

use crate::daemon::dashboard::api_v1::relay7;
use crate::daemon::dashboard::ApiState;
use crate::daemon::fabric::FabricHandle;
use crate::daemon::pace::Pace;
use crate::daemon::relay::netwatch::{self, NetEvent, NetWatch, Subscription};
use crate::daemon::relay::settings::{
    self as rs, CarrierKind, CarrierMode, ConsentKind, MeteredMatch, RelaySettings, SettingsError,
};
use crate::daemon::relay::{self, consent, gateway, metered};
use crate::util::clock;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use futures_util::{FutureExt, StreamExt};
use id111::keyset::NodeId;
use mesh111::envelope::{MAX_PACKET_LEN, MIN_PACKET_LEN};
use mesh111::fabric::{FabricError, FabricEvent, FabricSettings, PairVia};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use zeroize::Zeroizing;

use self::ntfy::{HoldEvent, HoldSlot, NtfyCarrier, NtfyConfig, NtfyStats};

/// Most frames one `forward_take` hands a flush (§5.9; the batches are packed from them).
pub const TAKE_MAX: usize = 256;

/// The fabric side of the hand-off API as the carrier sees it (§5.9, amendment 11):
/// [`FabricHandOff`] over the running fabric; P1's tests implement it with a fake.
pub trait HandOff: Send + Sync {
    /// Sealed frames owed to `target`, a `carrier` pair: forward puts and the `CUSTODY_ACK`s owed
    /// to it. An ack is consumed by this call (C7), unless handed back
    /// ([`HandOff::forward_unposted`]).
    fn forward_take(
        &self,
        target: NodeId,
        max: usize,
    ) -> BoxFuture<'_, Result<Vec<CarrierFrame>, CarrierError>>;
    /// What the carrier did with a put it took.
    fn forward_done(
        &self,
        custody_seq: u64,
        done: ForwardDone,
    ) -> BoxFuture<'_, Result<(), CarrierError>>;
    /// A sealed frame from `from` (a `carrier` pair) that arrived through the carrier; verified
    /// like any sealed packet, processed with no connection the way a mailbox item is (INTRO
    /// allowed).
    fn carrier_inbound(
        &self,
        from: NodeId,
        frame: Vec<u8>,
    ) -> BoxFuture<'_, Result<(), CarrierError>>;
    /// Re-arm every posted, unacknowledged put to `target` (§5.9 re-post triggers (2) "Flush now"
    /// and (3) a `since` miss); how many were re-armed. A hand-off with no posted marks answers 0.
    fn forward_repost(&self, _target: NodeId) -> BoxFuture<'_, Result<u32, CarrierError>> {
        async { Ok(0) }.boxed()
    }
    /// How many frames [`HandOff::forward_take`] would return for `target` now (read-only; what
    /// a `Retry` is tried again for). A hand-off that does not know answers 0.
    fn forward_owed(&self, _target: NodeId) -> BoxFuture<'_, u32> {
        async { 0 }.boxed()
    }
    /// Hand back the acks of a take whose batch was answered `Retry` (§5.9): owed again. A
    /// hand-off that keeps none drops them (C7: the far hub's re-post heals it).
    fn forward_unposted(
        &self,
        _target: NodeId,
        _acks: Vec<Vec<u8>>,
    ) -> BoxFuture<'_, Result<(), CarrierError>> {
        async { Ok(()) }.boxed()
    }
}

/// One `carrier` pair as a carrier sees it (§4.6, §6.2): this hub, the far hub, and the pairing's
/// carrier key.
pub struct Pair {
    /// This hub's NodeId (`NodeId_X` of `topic(X→Y)`, §6.2).
    pub own: NodeId,
    /// The far hub's NodeId.
    pub peer: NodeId,
    /// The ntfy `topic_key` (§6.2): BLAKE2b-256 keyed by the X25519 output behind the identity
    /// handle (M5), or keyed by `carrier.ntfy.topic_secret` when that is set. It names a mailbox;
    /// it protects no content. Never on any API.
    pub topic_key: Zeroizing<[u8; 32]>,
}

/// A carrier request that did not complete (§5.9, §6.2).
#[derive(Debug)]
pub enum CarrierError {
    /// Transient: no route, HTTP 429 or 5xx; the rows stay (`ForwardDone::Retry`).
    Retry(String),
    /// Refused: HTTP 413 (that message: `ForwardDone::Rejected`), or 401, 403 or an unexpected
    /// status (the request: the rows stay, `ForwardDone::Retry`).
    Rejected(&'static str),
    /// The saved `since` id is gone (the server lost its cache): read again with `since=all`, and
    /// re-post trigger (3) of §5.9.
    SinceMiss,
    /// The fabric side of the hand-off refused or failed.
    HandOff(String),
}

impl std::fmt::Display for CarrierError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CarrierError::Retry(why) => write!(f, "carrier: transient: {why}"),
            CarrierError::Rejected(why) => write!(f, "carrier: rejected: {why}"),
            CarrierError::SinceMiss => f.write_str("carrier: the saved since id is gone"),
            CarrierError::HandOff(why) => write!(f, "carrier: hand-off: {why}"),
        }
    }
}

impl std::error::Error for CarrierError {}

impl CarrierError {
    /// The server refused the token (HTTP 401 or 403).
    pub fn token_refused(&self) -> bool {
        matches!(self, CarrierError::Rejected(w) if w.contains("401") || w.contains("403"))
    }

    /// How what this answer left owed is tried again (§5.9).
    fn again(&self) -> Again {
        match self {
            CarrierError::Retry(_) => Again::Soon,
            CarrierError::Rejected(_) if !self.token_refused() => Again::Late,
            CarrierError::Rejected(_) | CarrierError::SinceMiss | CarrierError::HandOff(_) => {
                Again::No
            }
        }
    }
}

/// Whether the daemon's own wake tries again after a flush (module doc).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Again {
    /// Nothing was refused, or only a person's change helps (a refused token).
    #[default]
    No,
    /// The server or the route refused for now.
    Soon,
    /// The answer was not an ntfy server's (a sign-in page's redirect, a wrong address): it may
    /// never be one, so the wait grows to the longest there is, for the held pair too.
    Late,
}

/// A carrier (§5.9, the node111 side): ntfy in v1 (`ntfy.rs`), chatmail after the G10 log (§6.5,
/// row D12).
pub trait Carrier: Send + Sync {
    /// `"ntfy"`.
    fn id(&self) -> &'static str;
    /// The largest sealed frame one carrier message holds (§6.1 rule 3; ntfy: 3,068 B, §6.2).
    fn max_frame(&self) -> usize;
    /// Post `out` in custody order, batched; one outcome per frame (`None`: an ack, logged only,
    /// C7).
    fn flush<'a>(
        &'a self,
        pair: &'a Pair,
        out: Vec<CarrierFrame>,
    ) -> BoxFuture<'a, Vec<(Option<u64>, ForwardDone)>>;
    /// 5A: one poll of the pair's inbound topic; the frames go to [`HandOff::carrier_inbound`].
    fn drain<'a>(&'a self, pair: &'a Pair) -> BoxFuture<'a, Result<Vec<Vec<u8>>, CarrierError>>;
    /// 5B: the held stream of the pair's inbound topic.
    fn hold<'a>(&'a self, pair: &'a Pair) -> BoxStream<'a, Result<Vec<u8>, CarrierError>>;
}

// ---------------------------------------------------------------- the hand-off over the fabric

/// [`HandOff`] over the daemon's running fabric (`FabricHandle::fabric()`, §5.9). Holds the
/// handle weakly: a fabric that stopped answers [`CarrierError::HandOff`].
pub struct FabricHandOff {
    fabric: Weak<FabricHandle>,
    dropped: AtomicU64,
    /// A test hook: the next this many frames are answered `Err` ([`CarrierRuntime::fail_next_inbound`]).
    fail_next: AtomicU64,
}

impl FabricHandOff {
    /// The hand-off of `fabric`.
    pub fn new(fabric: &Arc<FabricHandle>) -> FabricHandOff {
        FabricHandOff {
            fabric: Arc::downgrade(fabric),
            dropped: AtomicU64::new(0),
            fail_next: AtomicU64::new(0),
        }
    }

    /// Frames dropped here: a size no sealed packet has (foreign bytes; the fabric counts the
    /// frames that fail `pair_mac`).
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn handle(&self) -> Result<Arc<FabricHandle>, CarrierError> {
        self.fabric
            .upgrade()
            .filter(|h| h.running())
            .ok_or_else(|| CarrierError::HandOff("the fabric is not running".into()))
    }
}

fn handoff_error(e: FabricError) -> CarrierError {
    CarrierError::HandOff(e.to_string())
}

/// Run `$call` on the running fabric of `$self`.
macro_rules! on_fabric {
    ($self:ident, |$f:ident| $call:expr) => {{
        let h = $self.handle()?;
        let $f = h
            .fabric()
            .ok_or_else(|| CarrierError::HandOff("the fabric is not running".into()))?;
        $call.await.map_err(handoff_error)
    }};
}

impl HandOff for FabricHandOff {
    fn forward_take(
        &self,
        target: NodeId,
        max: usize,
    ) -> BoxFuture<'_, Result<Vec<CarrierFrame>, CarrierError>> {
        async move { on_fabric!(self, |f| f.forward_take(target, max)) }.boxed()
    }

    fn forward_done(
        &self,
        custody_seq: u64,
        done: ForwardDone,
    ) -> BoxFuture<'_, Result<(), CarrierError>> {
        async move { on_fabric!(self, |f| f.forward_done(custody_seq, done)) }.boxed()
    }

    /// A frame of a size no sealed packet has is dropped and counted here (the fabric would refuse
    /// it as invalid, and the drain's cursor would never move past it); every other frame goes to
    /// the fabric, which drops and counts what fails `pair_mac` or is not from `from`.
    fn carrier_inbound(
        &self,
        from: NodeId,
        frame: Vec<u8>,
    ) -> BoxFuture<'_, Result<(), CarrierError>> {
        async move {
            if !(MIN_PACKET_LEN..=MAX_PACKET_LEN).contains(&frame.len()) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            if self.fail_next.load(Ordering::Relaxed) > 0
                && self
                    .fail_next
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                    .is_ok()
            {
                return Err(CarrierError::HandOff("a test fault".into()));
            }
            on_fabric!(self, |f| f.carrier_inbound(from, frame))
        }
        .boxed()
    }

    fn forward_repost(&self, target: NodeId) -> BoxFuture<'_, Result<u32, CarrierError>> {
        async move { on_fabric!(self, |f| f.forward_repost(target)) }.boxed()
    }

    fn forward_owed(&self, target: NodeId) -> BoxFuture<'_, u32> {
        async move { on_fabric!(self, |f| f.forward_owed(target)) }
            .map(|n: Result<u32, CarrierError>| n.unwrap_or(0))
            .boxed()
    }

    fn forward_unposted(
        &self,
        target: NodeId,
        acks: Vec<Vec<u8>>,
    ) -> BoxFuture<'_, Result<(), CarrierError>> {
        async move { on_fabric!(self, |f| f.forward_unposted(target, acks)) }.boxed()
    }
}

// ---------------------------------------------------------------- the runtime (row D11)

/// The runtime's environment (production: [`RuntimeOptions::production`]; tests choose).
#[derive(Clone)]
pub struct RuntimeOptions {
    /// The netlink address and route subscription (row D4); `None`: no netlink trigger.
    pub netwatch: Option<&'static NetWatch>,
    /// This node runs on Termux (5B runs as 5A, §3.1).
    pub termux: bool,
    /// The server's keepalive interval (5B read timeout = 3 ×, §6.2).
    pub keepalive: Duration,
    /// Connect timeout (5A and 5B).
    pub connect_timeout: Duration,
    /// 5A global timeout per request.
    pub request_timeout: Duration,
    /// The shortest and the longest wait between two rounds that only a change of the network asked
    /// for (`daemon/pace.rs`).
    pub net_wait: (Duration, Duration),
    /// The licensed-board rule (§12): `true` refuses every flush (no override). The daemon's is
    /// structural in v1 (no Layer 7 path rides a board: no sealed LoRa path), so it never refuses.
    pub licensed: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Which metered rules match the carrier's path now (§12;
    /// [`metered::active_by_default_route`] in the daemon).
    pub metered_active: Arc<dyn Fn(&MeteredMatch) -> bool + Send + Sync>,
    /// The shortest and the longest wait before a `Retry` is tried again (§5.9), for the pair
    /// 5B holds.
    pub retry_held: (Duration, Duration),
    /// The same for a 5A pair.
    pub retry_5a: (Duration, Duration),
}

impl RuntimeOptions {
    /// The daemon's: the process's netlink watch, this host's Termux detection, the P1 timeouts,
    /// no licensed path, metered rules matched by the default route.
    pub fn production() -> RuntimeOptions {
        RuntimeOptions {
            netwatch: Some(netwatch::global()),
            termux: crate::config::on_termux(),
            keepalive: ntfy::DEFAULT_KEEPALIVE,
            connect_timeout: ntfy::DEFAULT_CONNECT_TIMEOUT,
            request_timeout: ntfy::DEFAULT_REQUEST_TIMEOUT,
            net_wait: (Duration::from_secs(5), Duration::from_secs(15 * 60)),
            licensed: Arc::new(|| false),
            metered_active: Arc::new(metered::active_by_default_route),
            retry_held: (Duration::from_secs(5), Duration::from_secs(60)),
            retry_5a: (Duration::from_secs(60), Duration::from_secs(15 * 60)),
        }
    }
}

/// What a built carrier was built from (§6.3): a change of any of these rebuilds it; the same
/// key keeps it as it is.
#[derive(Clone, PartialEq, Eq)]
pub struct BuildKey {
    server: String,
    token: Option<rs::Secret>,
    topic_secret: Option<Zeroizing<[u8; rs::TOPIC_SECRET_LEN]>>,
    five_b: bool,
    termux_poll_min: u32,
}

impl std::fmt::Debug for BuildKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuildKey")
            .field("server", &self.server)
            .field("token", &self.token.is_some())
            .field("topic_secret", &self.topic_secret.is_some())
            .field("five_b", &self.five_b)
            .finish()
    }
}

impl BuildKey {
    /// The round a carrier built from this key runs at once, `last` being the key of the one
    /// before it (§5.9): a setting was corrected. None for the same key: a carrier switched off
    /// and on is asked nothing before an event (§3.1).
    fn round_after(&self, last: &BuildKey) -> Option<Request> {
        (self != last).then_some(Request::Settings)
    }

    /// What was posted under `last` is at another server or topic: it is posted once more
    /// ([`CarrierRuntime::reposts`]).
    fn moved_from(&self, last: &BuildKey) -> bool {
        self.server != last.server || self.topic_secret != last.topic_secret
    }
}

/// What the runtime did since it was made (tests, diagnostics; no secret, no address).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeStats {
    /// A carrier is built now.
    pub built: bool,
    /// Carriers built.
    pub builds: u64,
    /// Carriers torn down.
    pub teardowns: u64,
    /// Rounds run (each one or more flushes, posts or a check).
    pub rounds: u64,
    /// 5A flushes run (a drain, a post, a drain).
    pub flushes: u64,
    /// Rounds refused before any request (consent, metered cap, licensed board, refused token).
    pub refused: u64,
    /// Re-posts asked (`forward_repost` on Flush now and on a `since` miss).
    pub reposts_asked: u64,
    /// Pairs with a wake armed now (module doc): with none, the driver has no timer.
    pub waiting: usize,
}

#[derive(Default)]
struct Counters {
    builds: AtomicU64,
    teardowns: AtomicU64,
    rounds: AtomicU64,
    flushes: AtomicU64,
    refused: AtomicU64,
    reposts_asked: AtomicU64,
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The daemon's carrier hook (module doc).
pub struct CarrierRuntime {
    me: Weak<CarrierRuntime>,
    api: Weak<ApiState>,
    fabric: Weak<FabricHandle>,
    opts: RuntimeOptions,
    state: Mutex<Option<Arc<Built>>>,
    /// The one 5B thread, across rebuilds: a carrier built while the thread of the one before is
    /// still closing holds its stream once that thread has ended.
    hold_slot: Arc<HoldSlot>,
    /// What the last carrier was built from ([`BuildKey::round_after`]).
    last: Mutex<Option<BuildKey>>,
    /// The pairs whose posted puts went to a server or a topic corrected since: re-armed by the
    /// first round that reaches the pair, however many rounds are refused, or carriers replaced,
    /// before it.
    reposts: Mutex<HashSet<NodeId>>,
    /// [`Built::flush_lock`], across rebuilds: a round of a new carrier reads the posted marks
    /// only once the old one's request in flight has set them.
    flush_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serialises the carrier bound's writes (each writes the state current when it runs).
    bound: Arc<tokio::sync::Mutex<()>>,
    counters: Counters,
}

/// Register the daemon's carrier runtime as the `ApiState` carrier hook (`relay::start`, before
/// its first `reconfigure`), unless a hook is registered already. Builds nothing.
pub fn install(api: &Arc<ApiState>, fabric: &Arc<FabricHandle>) {
    if api.ext::<Arc<dyn relay::CarrierHook>>().is_some() {
        return;
    }
    let rt = CarrierRuntime::new(api, fabric, RuntimeOptions::production());
    api.insert_ext(rt.clone());
    api.insert_ext(rt as Arc<dyn relay::CarrierHook>);
}

/// Why a round runs no request (§6.1 rule 6, §12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The `carrier_enable` consent owed now is not recorded.
    Consent,
    /// A metered link's daily cap is reached.
    Metered,
    /// The path would ride a board marked licensed.
    Licensed,
}

impl CarrierRuntime {
    /// A runtime for `api` and `fabric` (nothing built until [`relay::CarrierHook::reconfigure`]).
    pub fn new(
        api: &Arc<ApiState>,
        fabric: &Arc<FabricHandle>,
        opts: RuntimeOptions,
    ) -> Arc<CarrierRuntime> {
        Arc::new_cyclic(|me| CarrierRuntime {
            me: me.clone(),
            api: Arc::downgrade(api),
            fabric: Arc::downgrade(fabric),
            opts,
            state: Mutex::new(None),
            hold_slot: Arc::default(),
            last: Mutex::new(None),
            reposts: Mutex::default(),
            flush_lock: Arc::default(),
            bound: Arc::new(tokio::sync::Mutex::new(())),
            counters: Counters::default(),
        })
    }

    /// The counters.
    pub fn stats(&self) -> RuntimeStats {
        let c = &self.counters;
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let built = lock(&self.state).clone();
        RuntimeStats {
            built: built.is_some(),
            waiting: built.map_or(0, |b| lock(&b.waits).armed()),
            builds: g(&c.builds),
            teardowns: g(&c.teardowns),
            rounds: g(&c.rounds),
            flushes: g(&c.flushes),
            refused: g(&c.refused),
            reposts_asked: g(&c.reposts_asked),
        }
    }

    /// The built carrier's counters (`None` while nothing is built).
    pub fn carrier_stats(&self) -> Option<NtfyStats> {
        lock(&self.state).as_ref().map(|b| b.carrier.stats())
    }

    /// The 5B thread is alive (the built carrier's, or a torn down one's still closing).
    pub fn holding(&self) -> bool {
        self.hold_slot.holding()
    }

    /// The pair the 5B stream holds now.
    pub fn held(&self) -> Option<NodeId> {
        lock(&self.state).as_ref().and_then(|b| *lock(&b.held))
    }

    /// Frames dropped by the hand-off for their size ([`FabricHandOff::dropped`]).
    pub fn dropped(&self) -> u64 {
        lock(&self.state)
            .as_ref()
            .map_or(0, |b| b.handoff.dropped())
    }

    /// A test hook, not an API: the built carrier's hand-off answers the next `n` frames with an
    /// error (as the fabric does for a pair that stopped being whole), so the C13 path of a frame
    /// the fabric did not take can be driven. Nothing while nothing is built.
    #[doc(hidden)]
    pub fn fail_next_inbound(&self, n: u64) {
        if let Some(b) = lock(&self.state).as_ref() {
            b.handoff.fail_next.store(n, Ordering::SeqCst);
        }
    }

    /// No round is queued or running (tests wait on it).
    pub fn idle(&self) -> bool {
        lock(&self.state)
            .as_ref()
            .is_none_or(|b| !b.running.load(Ordering::SeqCst))
    }

    fn settings(&self) -> Option<RelaySettings> {
        self.api.upgrade().map(|a| relay7::cell(&a).settings())
    }

    /// What the switches ask to be built (§6.3, §5.11): `None` unless the gateway is on, the
    /// carrier is ntfy with a server, its consent owed now is recorded and the hub role is on.
    fn wanted(&self, s: &RelaySettings) -> Option<BuildKey> {
        if !s.gateway_enabled() || s.carrier_kind() != CarrierKind::Ntfy {
            return None;
        }
        let server = s.ntfy_server()?;
        if !consent::holds(s, ConsentKind::CarrierEnable) {
            return None;
        }
        let fh = self.fabric.upgrade()?;
        if !fh.running() || !fh.persisted().fabric.hub_role {
            return None;
        }
        Some(BuildKey {
            server: server.to_string(),
            token: s.ntfy_token().cloned(),
            topic_secret: s.ntfy_topic_secret(),
            five_b: s.carrier_mode_for(self.opts.termux) == CarrierMode::FiveB,
            termux_poll_min: s.termux_poll_min(),
        })
    }

    /// Build the carrier `key` asks for; its driver requests `first` once it looked at the hold.
    fn build(&self, key: BuildKey, first: Option<Request>) -> Result<Arc<Built>, String> {
        let rt = tokio::runtime::Handle::try_current().map_err(|_| "no runtime".to_string())?;
        let fh = self
            .fabric
            .upgrade()
            .ok_or_else(|| "the fabric is gone".to_string())?;
        let f = fh
            .fabric()
            .ok_or_else(|| "the fabric is not running".to_string())?;
        let mut cfg = NtfyConfig::new(key.server.clone());
        cfg.token = key
            .token
            .as_ref()
            .map(|t| Zeroizing::new(t.expose().to_string()));
        cfg.keepalive = self.opts.keepalive;
        cfg.connect_timeout = self.opts.connect_timeout;
        cfg.request_timeout = self.opts.request_timeout;
        cfg.hold_slot = self.hold_slot.clone();
        let carrier = NtfyCarrier::new(cfg).map_err(|e| e.to_string())?;
        // subscribed before the bound is set, so the `Forward` events it raises are seen
        let events = f.subscribe();
        let net = match self.opts.netwatch {
            Some(w) => match w.subscribe(netwatch::Consumer::Carrier {
                termux_poll_min: key.termux_poll_min,
            }) {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("111 carrier: no address-change trigger: {e}");
                    None
                }
            },
            None => None,
        };
        let b = Arc::new(Built {
            own: f.node_id(),
            five_b: key.five_b,
            key,
            carrier,
            handoff: FabricHandOff::new(&fh),
            fabric: Arc::downgrade(&fh),
            api: self.api.clone(),
            rt: self.me.clone(),
            alive: AtomicBool::new(true),
            pairs: Mutex::new(HashMap::new()),
            held: Mutex::new(None),
            queue: Mutex::new(Queue::default()),
            running: AtomicBool::new(false),
            net_pace: Mutex::new(Pace::new(self.opts.net_wait)),
            flush_lock: self.flush_lock.clone(),
            counted: AtomicU64::new(0),
            over: Mutex::new(Vec::new()),
            repaced: tokio::sync::Notify::new(),
            denied: AtomicBool::new(false),
            refused: AtomicBool::new(false),
            waits: Mutex::default(),
            waits_moved: tokio::sync::Notify::new(),
            rehold: tokio::sync::Notify::new(),
            corrected: Mutex::new(first),
            driver: Mutex::new(None),
        });
        let task = rt.spawn(drive(b.clone(), net, events));
        *lock(&b.driver) = Some(task);
        bump(&self.counters.builds);
        Ok(b)
    }

    /// Write the carrier bound the state now calls for (serialised; module doc).
    fn sync_bound(&self) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let me = self.me.clone();
        let one = self.bound.clone();
        rt.spawn(async move {
            let _one = one.lock().await;
            let Some(me) = me.upgrade() else { return };
            let want = lock(&me.state).as_ref().map(|b| b.carrier.max_frame());
            let Some(fh) = me.fabric.upgrade() else {
                return;
            };
            if let Some(f) = fh.fabric() {
                if let Err(e) = f.set_carrier_max_frame(want).await {
                    eprintln!("111 carrier: the carrier bound was not set: {e}");
                }
            }
        });
    }

    /// The refusal owed before a flush now (§6.1 rule 6), if any.
    pub fn refusal(&self) -> Option<Refusal> {
        let b = lock(&self.state).clone();
        self.refusal_of(b.as_deref())
    }

    /// [`CarrierRuntime::refusal`] with `b`'s bytes not yet in the saved window counted (§12):
    /// a cap reached by the flush before stops the next one, in the same round too.
    fn refusal_of(&self, b: Option<&Built>) -> Option<Refusal> {
        let s = self.settings()?;
        if !consent::holds(&s, ConsentKind::CarrierEnable) {
            return Some(Refusal::Consent);
        }
        if self.remaining(&s, b) == Some(0) {
            return Some(Refusal::Metered);
        }
        if (self.opts.licensed)() {
            return Some(Refusal::Licensed);
        }
        None
    }

    /// The carrier bytes left before a metered cap (§12; `None`: no active rule, no limit),
    /// counting `b`'s bytes not yet in the saved window. No clock or file read with no rule.
    fn remaining(&self, s: &RelaySettings, b: Option<&Built>) -> Option<u64> {
        if s.metered().is_empty() {
            return None;
        }
        let unsaved = b.map_or(0, Built::unsaved);
        metered::remaining(
            s.metered(),
            s.metered_window(),
            metered::Clock::now().as_ref(),
            &*self.opts.metered_active,
            unsaved,
        )
    }

    /// Hand the carrier the byte count its sockets stop at (§12: the budget left; module doc).
    fn update_wire_limit(&self, b: &Built) {
        let left = self.settings().and_then(|s| self.remaining(&s, Some(b)));
        let limit = left.map_or(u64::MAX, |l| b.carrier.stats().wire_bytes.saturating_add(l));
        b.carrier.set_wire_limit(limit);
    }

    /// A person's request: the server is asked again whatever it refused (§5.9).
    fn ask(&self, r: Request) -> bool {
        let b = lock(&self.state).clone();
        b.is_some_and(|b| {
            b.rehold();
            b.request(r)
        })
    }

    /// Which metered rules hold now. What passed until here is saved for those that held before: a
    /// link is charged for what went over it, to the two seconds a change of the route is debounced.
    /// While nothing can be saved a metered link pays for the links after it too: too much, never too
    /// little, and until the first save that works.
    async fn look(&self, b: &Built) {
        let mut now: Vec<MeteredMatch> = self.settings().map_or_else(Vec::new, |s| {
            let rules = s.metered().iter().map(|l| &l.matcher);
            rules
                .filter(|m| (self.opts.metered_active)(m))
                .cloned()
                .collect()
        });
        if *lock(&b.over) != now {
            let saved = b.counted.load(Ordering::SeqCst);
            let unsaved = b.unsaved() > 0;
            if unsaved {
                self.persist(b, &[]).await;
            }
            let failed = unsaved && b.counted.load(Ordering::SeqCst) == saved;
            let mut over = lock(&b.over);
            if failed {
                // what they passed over still pays for them, at the next save that works
                now.retain(|m| !over.contains(m));
                over.extend(now);
            } else {
                *over = now;
            }
        }
        self.update_wire_limit(b);
    }

    /// Record what the server answered (§3.2). A budget that was spent on the way is a refusal and
    /// shown as one. A drain, a stream or the health route that answers does not clear a token
    /// refused on a post: the rows are still owed.
    fn checked(&self, b: &Built, outcome: Result<(), CarrierError>) {
        gateway::record_check(match outcome {
            Ok(()) if b.denied.load(Ordering::SeqCst) => Err(TOKEN_REFUSED.into()),
            Ok(()) => Ok(()),
            Err(_) if self.refusal_of(Some(b)).is_some() => return,
            Err(e) => Err(reason(&e).into()),
        });
        relay::changed();
    }

    /// One round of queued work (module doc), under the built carrier's flush lock. Whether frames
    /// moved.
    async fn round(&self, b: &Arc<Built>, q: Queue) -> bool {
        bump(&self.counters.rounds);
        if q.asked {
            b.denied.store(false, Ordering::SeqCst);
        }
        let pairs = b.carrier_pairs();
        b.forget_unpaired(&pairs);
        let held = *lock(&b.held);
        let mut work: Vec<(NodeId, bool)> = Vec::new();
        for p in &pairs {
            // the 5B pair is only posted to (its stream drains it); a 5A pair asked only for a
            // post (never in v1's requests) is flushed whole
            if q.all
                || [&q.flush, &q.post, &q.drained, &q.wake]
                    .iter()
                    .any(|s| s.contains(p))
            {
                work.push((*p, held == Some(*p)));
            }
        }
        let health = q.check && work.iter().all(|(_, post)| *post);
        if work.is_empty() && !health {
            return false;
        }
        let held_pair = held.and_then(|h| lock(&b.pairs).get(&h).cloned());
        self.look(b).await;
        // with the token refused (§5.9) only a check asks the server anything
        let denied = !q.check && b.denied.load(Ordering::SeqCst);
        let refusal = self.refusal_of(Some(b));
        if refusal.is_some() || denied {
            bump(&self.counters.refused);
            if refusal.is_some() {
                b.refused.store(true, Ordering::SeqCst);
            }
            match refusal {
                Some(r) => eprintln!("111 carrier: no flush ({r:?})"),
                None => eprintln!("111 carrier: no flush (the token was refused)"),
            }
            // what the held stream moved is still saved and counted (§12, C13)
            let touched: Vec<Arc<Pair>> = held_pair.into_iter().collect();
            self.persist(b, &touched).await;
            relay::changed();
            return false;
        }
        let mut touched: Vec<Arc<Pair>> = Vec::new();
        let mut moved = false;
        if health {
            let outcome = b.carrier.health().await;
            self.checked(b, outcome);
        }
        for (peer, post_only) in work {
            // torn down meanwhile (the gateway or the carrier switched off): nothing more is sent
            if !b.alive.load(Ordering::SeqCst) {
                break;
            }
            // before every flush (§6.1 rule 6): a cap reached by the flush before stops the next
            // (its bytes are counted though not yet saved, `refusal_of`)
            if self.refusal_of(Some(b)).is_some() {
                bump(&self.counters.refused);
                b.refused.store(true, Ordering::SeqCst);
                break;
            }
            let pair = match b.pair(peer).await {
                Ok(p) => p,
                Err(why) => {
                    gateway::record_check(Err(why.to_string()));
                    continue;
                }
            };
            if q.repost || lock(&self.reposts).contains(&peer) {
                self.repost(b, peer).await;
            }
            // what was asked besides the wake; and is the wake's own work still there?
            let event = q.all
                || q.flush.contains(&peer)
                || q.post.contains(&peer)
                || (q.drained.contains(&peer) && !lock(&b.waits).due_later(&peer));
            let run = if event {
                q.through || !lock(&b.waits).closed(&peer, Instant::now())
            } else {
                let untried = lock(&b.waits).untried(&peer);
                lock(&b.waits).fired(&peer)
                    && b.handoff.forward_owed(peer).await > 0
                    && self.may_retry(b, post_only || untried)
            };
            if run {
                let flushed = if post_only {
                    let p = b.post(self, &pair).await;
                    Flush {
                        moved: p.posted > 0,
                        again: p.again,
                        more: p.more,
                    }
                } else {
                    bump(&self.counters.flushes);
                    self.flush_5a(b, &pair).await
                };
                moved |= flushed.moved;
                self.wait_or_not(b, peer, post_only, flushed.again, true)
                    .await;
                if flushed.more {
                    // the rest is a round of its own (its refusal checked again)
                    b.request(if post_only {
                        Request::Post(peer)
                    } else {
                        Request::Pair(Some(peer))
                    });
                }
            } else if event {
                // the server's `Retry-After` holds it back: what is owed goes on the wake after it
                self.wait_or_not(b, peer, post_only, Again::Soon, false)
                    .await;
            } else {
                b.set_wait(|w| w.drop_fired(&peer));
            }
            touched.push(pair);
        }
        if let Some(p) = held_pair {
            if !touched.iter().any(|t| t.peer == p.peer) {
                touched.push(p);
            }
        }
        self.persist(b, &touched).await;
        // a flush is one that moved frames: a failed drain or a bare check is no flush (§3.5)
        if moved {
            gateway::record_flush();
        }
        relay::changed();
        moved
    }

    async fn repost(&self, b: &Built, peer: NodeId) {
        bump(&self.counters.reposts_asked);
        match b.handoff.forward_repost(peer).await {
            Ok(_) => {
                lock(&self.reposts).remove(&peer);
            }
            Err(e) => eprintln!("111 carrier: re-post not armed: {e}"),
        }
    }

    /// A `Retry` to this pair may be tried again on the daemon's own wake (module doc): not past
    /// the metered cap, and in 5A not on a metered link at all. What stays owed then goes on the
    /// next event, or on the settings write that lifts it ([`Built::refused`]).
    fn may_retry(&self, b: &Built, held: bool) -> bool {
        let may = self.refusal_of(Some(b)).is_none()
            && (held
                || self
                    .settings()
                    .is_some_and(|s| self.remaining(&s, Some(b)).is_none()));
        if !may {
            b.refused.store(true, Ordering::SeqCst);
        }
        may
    }

    /// After a flush of `peer`, or one the server's `Retry-After` held back (not `tried`: its wake
    /// is a first try, which a metered link allows in 5A too): arm its wake when there is an
    /// [`Again`] and frames are still owed, else drop it (module doc).
    async fn wait_or_not(&self, b: &Built, peer: NodeId, held: bool, again: Again, tried: bool) {
        let retry_after = b.carrier.take_retry_after();
        let mut bounds = if held {
            self.opts.retry_held
        } else {
            self.opts.retry_5a
        };
        if again == Again::Late {
            bounds.1 = self.opts.retry_5a.1;
        }
        let owed = b.handoff.forward_owed(peer).await > 0;
        let arm = again != Again::No && owed && self.may_retry(b, held || !tried);
        let now = Instant::now();
        b.set_wait(|w| {
            match retry_after {
                Some(t) => w.close(peer, now + t),
                None if again == Again::No => w.open(&peer),
                None => {}
            }
            if arm {
                w.arm(peer, bounds, now, !tried);
            } else {
                w.drop_wake(&peer);
            }
        });
        // torn down while its request was in flight: no wake here, and the carrier built since saw
        // nothing owed when it started, so it is told
        if owed && !b.alive.load(Ordering::SeqCst) {
            let now = lock(&self.state).clone();
            if let Some(now) = now {
                now.request(Request::Pair(Some(peer)));
            }
        }
    }

    /// The §6.2 5A flush of one pair: drain (the §3.2 check), post, drain once, stop. Stops
    /// between its steps once the carrier is torn down.
    async fn flush_5a(&self, b: &Built, pair: &Pair) -> Flush {
        let mut out = Flush::default();
        let drained = b.carrier.drain_into(pair, &b.handoff).await;
        // also when the read after the miss failed: what the server lost is owed again
        if b.carrier.take_missed(pair) {
            self.repost(b, pair.peer).await;
        }
        out.moved = match drained {
            Ok(d) => {
                self.checked(b, Ok(()));
                d.frames > 0
            }
            Err(e) => {
                if e.token_refused() {
                    // the next event drains again; a settings write asks at once
                    b.refused.store(true, Ordering::SeqCst);
                }
                out.again = e.again();
                self.checked(b, Err(e));
                return out;
            }
        };
        if !b.alive.load(Ordering::SeqCst) {
            return out;
        }
        let posted = b.post(self, pair).await;
        out.moved |= posted.posted > 0;
        out.again = posted.again;
        out.more = posted.more;
        if posted.taken > 0 && b.alive.load(Ordering::SeqCst) {
            match b.carrier.drain_into(pair, &b.handoff).await {
                Ok(d) => out.moved |= d.frames > 0,
                Err(e) => self.checked(b, Err(e)),
            }
        }
        out
    }

    /// Save what the round moved (§6.2, C13; §12): the drain cursors of `touched` the fabric took,
    /// the cursors of topics no current `carrier` pair reads removed (an unpair, a re-pair or a
    /// `topic_secret` change leaves one; the file holds at most `MAX_DRAIN_TOPICS`), and the
    /// carrier's bytes since the last count in the metered window (only with a metered rule set).
    /// One `relay.json` update, none when nothing moved, under the settings cell's write lock
    /// (the PATCH route's), so the cell never goes back to an older snapshot. A cursor the file
    /// refuses is skipped, never the rest; bytes whose write failed are counted next time.
    async fn persist(&self, b: &Built, touched: &[Arc<Pair>]) {
        let Some(api) = self.api.upgrade() else {
            return;
        };
        let live = if b.alive.load(Ordering::SeqCst) {
            b.live_topics().await
        } else {
            None
        };
        let cell = relay7::cell(&api);
        let write = cell.write_lock().await;
        let s = cell.settings();
        let mut cursors: Vec<(String, Option<String>)> = touched
            .iter()
            .filter_map(|p| {
                let topic = ntfy::inbound_topic(p);
                let now = b.carrier.cursor(p);
                (s.drain_cursor(&topic) != now.as_deref()).then_some((topic, now))
            })
            .collect();
        if let Some(live) = &live {
            for (topic, _) in s.drain_cursors() {
                if !live.contains(topic) && !cursors.iter().any(|(t, _)| t == topic) {
                    cursors.push((topic.to_string(), None));
                }
            }
            // forgotten first: room for the live ones
            cursors.sort_by_key(|(_, id)| id.is_some());
        }
        let wire = b.carrier.stats().wire_bytes;
        let delta = wire.saturating_sub(b.counted.load(Ordering::SeqCst));
        let count = delta > 0 && !s.metered().is_empty();
        if s.metered().is_empty() {
            // no rule: nothing is counted (§12), and nothing moved now counts later
            b.counted.store(wire, Ordering::SeqCst);
        }
        if !cursors.is_empty() || count {
            let state_dir = api.layout.state_dir();
            let over = lock(&b.over).clone();
            let written = tokio::task::spawn_blocking(move || {
                rs::update(&state_dir, |s| {
                    for (topic, id) in &cursors {
                        if let Err(e) = s.set_drain_cursor(topic, id.as_deref()) {
                            eprintln!("111 carrier: a drain position was not saved: {e}");
                        }
                    }
                    if count {
                        if let Some(clock) = metered::Clock::now() {
                            let mut w = s.metered_window().clone();
                            let links = s.metered().to_vec();
                            if metered::count(&links, &mut w, &clock, &|m| over.contains(m), delta)
                            {
                                s.set_metered_window(w)?;
                            }
                        }
                    }
                    Ok::<(), SettingsError>(())
                })
            })
            .await;
            match written {
                Ok(Ok((after, _))) => {
                    cell.replace(after);
                    if count {
                        b.counted.fetch_add(delta, Ordering::SeqCst);
                    }
                }
                Ok(Err(e)) => eprintln!("111 carrier: the drain position was not saved: {e}"),
                Err(e) => eprintln!("111 carrier: the drain position was not saved: {e}"),
            }
        }
        drop(write);
        self.update_wire_limit(b);
    }
}

impl relay::CarrierHook for CarrierRuntime {
    /// Build, rebuild or tear down what the switches say (module doc); cheap when nothing changed.
    fn reconfigure(&self, settings: &RelaySettings) {
        let want = self.wanted(settings);
        let mut st = lock(&self.state);
        if st.as_ref().map(|b| &b.key) == want.as_ref() {
            // the same carrier: what was refused is asked again (a cap raised and consented, a
            // token accepted again at the server), and what waited for it goes at once
            if let Some(b) = st.as_ref() {
                let denied = b.denied.swap(false, Ordering::SeqCst);
                if b.refused.swap(false, Ordering::SeqCst) || denied {
                    *lock(&b.corrected) = Some(Request::Settings);
                }
                b.rehold.notify_one();
            }
            return;
        }
        let old = st.take();
        let built = want.and_then(|k| {
            let last = lock(&self.last).clone();
            let first = last.as_ref().and_then(|l| k.round_after(l));
            if last.is_some_and(|l| k.moved_from(&l)) {
                let pairs = self
                    .fabric
                    .upgrade()
                    .map(|f| carrier_pairs_of(&f.persisted().fabric));
                lock(&self.reposts).extend(pairs.unwrap_or_default());
            }
            match self.build(k, first) {
                Ok(b) => {
                    *lock(&self.last) = Some(b.key.clone());
                    Some(b)
                }
                Err(e) => {
                    eprintln!("111 carrier: not built: {e}");
                    None
                }
            }
        });
        *st = built;
        drop(st);
        if let Some(o) = old {
            o.teardown();
            bump(&self.counters.teardowns);
            // the bytes it moved since the last count still count (§12)
            if let (Some(me), Ok(h)) = (self.me.upgrade(), tokio::runtime::Handle::try_current()) {
                h.spawn(async move { me.persist(&o, &[]).await });
            }
        }
        self.sync_bound();
        relay::changed();
    }

    /// "Check now" (§3.2 (c)): the drain of every `carrier` pair (one request each when nothing
    /// is owed; a check that returns frames is the first step of a flush), or, with none paired,
    /// the server's health route. `false` while nothing is built.
    fn check(&self) -> bool {
        self.ask(Request::Check)
    }

    /// "Flush now" (§5.9 re-post trigger (2), §6.2): every `carrier` pair flushed, each posted and
    /// unacknowledged put posted once more. `false` while nothing is built.
    fn flush(&self) -> bool {
        self.ask(Request::FlushNow)
    }

    fn metered_cap_reached(&self) -> bool {
        let b = lock(&self.state).clone();
        self.settings()
            .is_some_and(|s| self.remaining(&s, b.as_deref()) == Some(0))
    }

    fn licensed_board(&self) -> bool {
        (self.opts.licensed)()
    }

    fn topics(&self, peer: NodeId) -> BoxFuture<'_, Option<(String, String)>> {
        let b = lock(&self.state).clone();
        Box::pin(async move {
            let p = b?.pair(peer).await.ok()?;
            Some((ntfy::outbound_topic(&p), ntfy::inbound_topic(&p)))
        })
    }
}

/// [`reason`] of a refused token.
const TOKEN_REFUSED: &str = "The carrier refused the token.";

/// A fixed sentence for the `gateway` row's `detail.error` (the agent's bearer reads it): never a
/// URL, a topic, a token or the server's words.
pub fn reason(e: &CarrierError) -> &'static str {
    match e {
        CarrierError::Retry(_) => "The carrier did not answer.",
        e if e.token_refused() => TOKEN_REFUSED,
        CarrierError::Rejected(w) if w.contains("413") => {
            "The carrier refused a message as too large."
        }
        CarrierError::Rejected(w) if w.contains("unexpected status") => {
            "The answer was not an ntfy server's: a wrong address, or a sign-in page."
        }
        CarrierError::Rejected(_) => "The carrier refused the request.",
        CarrierError::SinceMiss => "The carrier lost the messages it held.",
        CarrierError::HandOff(_) => "The fabric did not take the carrier's frames.",
    }
}

/// What is asked of a built carrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    /// "Check now".
    Check,
    /// "Flush now".
    FlushNow,
    /// A debounced address or route change.
    Net,
    /// The Termux poll that could not see whether the network changed (§3.4): as
    /// [`Request::Net`], but a timer of ours, so a `Retry-After` holds it back.
    Poll,
    /// `FabricEvent::Forward` for a 5A pair, or the fabric's events lost (`pair = None`: all).
    Pair(Option<NodeId>),
    /// One post for the 5B pair (a `Forward` event, or the stream accepted).
    Post(NodeId),
    /// A drain boundary of the 5B stream: as [`Request::Post`], but while the pair's wake is armed
    /// what is owed goes with it, so what a server writes on the stream buys no request.
    Drained(NodeId),
    /// The pair's wake after a `Retry` ([`Waits`]).
    Wake(NodeId),
    /// A settings write corrected something ([`Built::corrected`]).
    Settings,
}

/// Requests coalesced until the next round.
#[derive(Debug, Default)]
struct Queue {
    all: bool,
    /// Something changed or a person asked: a `Retry-After` does not hold it back.
    through: bool,
    check: bool,
    /// A person asked: posts go again after a refused token (§5.9).
    asked: bool,
    repost: bool,
    /// A change of the network is among them.
    net: bool,
    flush: HashSet<NodeId>,
    post: HashSet<NodeId>,
    drained: HashSet<NodeId>,
    wake: HashSet<NodeId>,
}

impl Queue {
    fn add(&mut self, r: Request) {
        match r {
            Request::Check | Request::Net | Request::Poll | Request::FlushNow => {
                self.all = true;
                self.check = true;
                self.net |= r == Request::Net;
                self.through |= r != Request::Poll;
                self.asked |= matches!(r, Request::Check | Request::FlushNow);
                self.repost |= r == Request::FlushNow;
            }
            Request::Pair(None) => self.all = true,
            Request::Settings => {
                self.all = true;
                self.through = true;
            }
            Request::Pair(Some(p)) => {
                self.flush.insert(p);
            }
            Request::Post(p) => {
                self.post.insert(p);
            }
            Request::Drained(p) => {
                self.drained.insert(p);
            }
            Request::Wake(p) => {
                self.wake.insert(p);
            }
        }
    }

    fn is_empty(&self) -> bool {
        !self.all
            && !self.check
            && self.flush.is_empty()
            && self.post.is_empty()
            && self.drained.is_empty()
            && self.wake.is_empty()
    }
}

/// One pair's wake after a `Retry`.
#[derive(Debug)]
struct Wake {
    step: Duration,
    /// When it is due; `None` once it fired (the round it asked for is on its way).
    at: Option<Instant>,
    /// It stands for an event that a `Retry-After` held back: a first try, not another one.
    untried: bool,
}

/// The pairs a `Retry` is owed another try (module doc). The driver sleeps until the first of
/// the wakes, on one single-shot timer; with none it has no timer.
#[derive(Debug, Default)]
struct Waits {
    wakes: HashMap<NodeId, Wake>,
    /// The server asked for no request before this (`Retry-After`), whether or not a wake is
    /// armed: an instant to compare with, never a timer.
    closed: HashMap<NodeId, Instant>,
}

impl Waits {
    /// Arm `peer`'s wake: the wait doubles from `min` to `max` each time a wake was in vain (a
    /// flush some event asked for meanwhile moves nothing), and never ends before the server's
    /// `Retry-After`.
    fn arm(&mut self, peer: NodeId, (min, max): (Duration, Duration), now: Instant, untried: bool) {
        let untried = untried || (self.due_later(&peer) && self.untried(&peer));
        let (step, at) = match self.wakes.get(&peer).map(|w| (w.step, w.at)) {
            Some((step, Some(at))) => (step, at),
            Some((step, None)) => {
                let step = step.saturating_mul(2).min(max);
                (step, now + step)
            }
            None => (min, now + min),
        };
        let at = Some(self.closed.get(&peer).map_or(at, |c| at.max(*c)));
        self.wakes.insert(peer, Wake { step, at, untried });
    }

    /// No request to `peer`'s topics before `until`.
    fn close(&mut self, peer: NodeId, until: Instant) {
        self.closed.insert(peer, until);
    }

    /// The server answered: nothing holds `peer` back.
    fn open(&mut self, peer: &NodeId) {
        self.closed.remove(peer);
    }

    fn drop_wake(&mut self, peer: &NodeId) {
        self.wakes.remove(peer);
    }

    /// Forget `peer`'s wake once it fired; one armed since stays.
    fn drop_fired(&mut self, peer: &NodeId) {
        if self.fired(peer) {
            self.drop_wake(peer);
        }
    }

    /// Forget every pair not in `pairs`.
    fn keep(&mut self, pairs: &[NodeId]) {
        self.wakes.retain(|id, _| pairs.contains(id));
        self.closed.retain(|id, _| pairs.contains(id));
    }

    /// `peer`'s wake is armed and has not fired.
    fn due_later(&self, peer: &NodeId) -> bool {
        self.wakes.get(peer).is_some_and(|w| w.at.is_some())
    }

    fn untried(&self, peer: &NodeId) -> bool {
        self.wakes.get(peer).is_some_and(|w| w.untried)
    }

    fn fired(&self, peer: &NodeId) -> bool {
        self.wakes.get(peer).is_some_and(|w| w.at.is_none())
    }

    /// The server asked for no request yet.
    fn closed(&self, peer: &NodeId, now: Instant) -> bool {
        self.closed.get(peer).is_some_and(|c| now < *c)
    }

    fn armed(&self) -> usize {
        self.wakes.values().filter(|w| w.at.is_some()).count()
    }

    fn next(&self) -> Option<Instant> {
        self.wakes.values().filter_map(|w| w.at).min()
    }

    /// The pairs whose wake is due at `now`, marked fired.
    fn fire(&mut self, now: Instant) -> Vec<NodeId> {
        self.wakes
            .iter_mut()
            .filter(|(_, w)| w.at.is_some_and(|at| at <= now))
            .map(|(p, w)| {
                w.at = None;
                *p
            })
            .collect()
    }
}

/// One built carrier (module doc).
struct Built {
    key: BuildKey,
    own: NodeId,
    five_b: bool,
    carrier: NtfyCarrier,
    handoff: FabricHandOff,
    fabric: Weak<FabricHandle>,
    api: Weak<ApiState>,
    rt: Weak<CarrierRuntime>,
    alive: AtomicBool,
    /// The `carrier` pairs' topic keys, made at their first flush.
    pairs: Mutex<HashMap<NodeId, Arc<Pair>>>,
    /// The pair the 5B stream holds.
    held: Mutex<Option<NodeId>>,
    queue: Mutex<Queue>,
    running: AtomicBool,
    /// When a change of the network may start the next round.
    net_pace: Mutex<Pace>,
    /// A round has told `net_pace` how it went: what waits for the next one asks again.
    repaced: tokio::sync::Notify,
    /// The metered rules the unsaved bytes count for ([`CarrierRuntime::look`]).
    over: Mutex<Vec<MeteredMatch>>,
    /// One round or 5B delivery at a time (a drain boundary is one unit).
    flush_lock: Arc<tokio::sync::Mutex<()>>,
    /// `NtfyStats::wire_bytes` already counted in the metered window (moved on only by
    /// `persist`, under the settings cell's write lock).
    counted: AtomicU64,
    /// The server refused the token on a post (§5.9): no post until a settings write, a
    /// person's request ([`Queue::asked`]) or a rebuild.
    denied: AtomicBool,
    /// A refusal ([`Refusal`]), a metered link, or a token refused on a drain held something back
    /// since the last settings write: the next one asks again.
    refused: AtomicBool,
    waits: Mutex<Waits>,
    /// [`Built::waits`] moved: the driver reads its next wake again.
    waits_moved: tokio::sync::Notify,
    /// A settings write that changed nothing built, or a person's "Check now" or "Flush now": the
    /// driver looks at the 5B hold again.
    rehold: tokio::sync::Notify,
    /// The round a settings write asks for (§5.9); the driver requests it once it looked at the
    /// hold, so the round knows which pair the stream reads.
    corrected: Mutex<Option<Request>>,
    driver: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// What one post did ([`Built::post`]).
#[derive(Debug, Clone, Copy, Default)]
struct Posted {
    /// Frames `forward_take` returned.
    taken: usize,
    /// Of those, accepted by the server.
    posted: usize,
    /// What the answer that stopped it leaves owed.
    again: Again,
    /// A whole [`TAKE_MAX`] was taken and nothing stopped it: more may be owed, and no event
    /// comes for it.
    more: bool,
}

/// What one flush of a pair did.
#[derive(Debug, Clone, Copy, Default)]
struct Flush {
    /// Frames moved (read in or posted).
    moved: bool,
    /// [`Posted::again`], or a first drain the server did not answer.
    again: Again,
    /// [`Posted::more`].
    more: bool,
}

impl Built {
    /// The bytes at the sockets that the metered window does not have yet.
    fn unsaved(&self) -> u64 {
        let wire = self.carrier.stats().wire_bytes;
        wire.saturating_sub(self.counted.load(Ordering::SeqCst))
    }

    /// Queue `r` and start a round task unless one runs (it picks the request up).
    fn request(self: &Arc<Self>, r: Request) -> bool {
        if !self.alive.load(Ordering::SeqCst) {
            return false;
        }
        lock(&self.queue).add(r);
        if self.running.swap(true, Ordering::SeqCst) {
            return true;
        }
        let (Some(rt), Ok(h)) = (self.rt.upgrade(), tokio::runtime::Handle::try_current()) else {
            self.running.store(false, Ordering::SeqCst);
            return false;
        };
        h.spawn(run_queue(rt, self.clone()));
        true
    }

    /// The 5B hold looks again at what refused it.
    fn rehold(&self) {
        if self.five_b {
            self.rehold.notify_one();
        }
    }

    /// Request the round a settings write asked for, if one did.
    fn after_settings(self: &Arc<Self>) {
        let r = lock(&self.corrected).take();
        if let Some(r) = r {
            self.request(r);
        }
    }

    fn teardown(&self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(t) = lock(&self.driver).take() {
            t.abort();
        }
        *lock(&self.held) = None;
        *lock(&self.waits) = Waits::default();
        lock(&self.pairs).clear();
        *lock(&self.queue) = Queue::default();
    }

    /// The whole `carrier` pairs, in `paired_hubs` order (none with the hub role off).
    fn carrier_pairs(&self) -> Vec<NodeId> {
        let Some(fh) = self.fabric.upgrade() else {
            return Vec::new();
        };
        carrier_pairs_of(&fh.persisted().fabric)
    }

    fn forget_unpaired(&self, pairs: &[NodeId]) {
        lock(&self.pairs).retain(|id, _| pairs.contains(id));
        self.set_wait(|w| w.keep(pairs));
    }

    /// Change the waits; the driver follows when the next wake moved. Nothing once torn down.
    fn set_wait(&self, f: impl FnOnce(&mut Waits)) {
        let mut w = lock(&self.waits);
        let before = w.next();
        if self.alive.load(Ordering::SeqCst) {
            f(&mut w);
        }
        if w.next() != before {
            self.waits_moved.notify_one();
        }
    }

    /// The inbound topics of every whole `carrier` pair now; `None` (prune nothing) while the hub
    /// role is off or a pair's keys are not known here.
    async fn live_topics(&self) -> Option<HashSet<String>> {
        let fh = self.fabric.upgrade()?;
        if !fh.persisted().fabric.hub_role {
            return None;
        }
        let mut out = HashSet::new();
        for peer in self.carrier_pairs() {
            let p = self.pair(peer).await.ok()?;
            out.insert(ntfy::inbound_topic(&p));
        }
        Some(out)
    }

    /// The pair's carrier view (§6.2 "Topic"), made once: the far hub's encryption key from its
    /// contact row, the X25519 output behind the identity handle (or `topic_secret`), the
    /// topic key; the saved drain position restored.
    async fn pair(&self, peer: NodeId) -> Result<Arc<Pair>, &'static str> {
        if let Some(p) = lock(&self.pairs).get(&peer) {
            return Ok(p.clone());
        }
        const NO_KEYS: &str = "The paired hub's keys are not known here.";
        let fh = self.fabric.upgrade().ok_or(NO_KEYS)?;
        let (Some(f), Some(sealer)) = (fh.fabric(), fh.sealer()) else {
            return Err(NO_KEYS);
        };
        let id = peer.to_bytes();
        let row = f
            .with_store(move |s| s.contact(&id))
            .await
            .map_err(|_| NO_KEYS)?
            .map_err(|_| NO_KEYS)?
            .ok_or(NO_KEYS)?;
        let peer_enc = row.enc_pubkey;
        let own_enc = sealer.enc_pubkey();
        let key = match &self.key.topic_secret {
            Some(k) => k.clone(),
            None => sealer
                .carrier_topic_x25519(&peer_enc)
                .map_err(|_| NO_KEYS)?,
        };
        let topic_key = ntfy::topic_key(&key, &own_enc, &peer_enc).ok_or(NO_KEYS)?;
        let pair = Arc::new(Pair {
            own: self.own,
            peer,
            topic_key,
        });
        let saved = self.api.upgrade().and_then(|a| {
            relay7::cell(&a)
                .settings()
                .drain_cursor(&ntfy::inbound_topic(&pair))
                .map(str::to_string)
        });
        if self.carrier.restore_cursor(&pair, saved).is_err() {
            let _ = self.carrier.restore_cursor(&pair, None);
        }
        Ok(lock(&self.pairs).entry(peer).or_insert(pair).clone())
    }

    /// Post what the fabric owes `pair` (`forward_take`, in custody order, batched), and report
    /// each put's outcome (`forward_done`); the acks whose batch was answered `Retry` go back to
    /// the fabric (`forward_unposted`: owed as the puts are). Nothing once torn down, or while
    /// the token is refused.
    async fn post(&self, rt: &CarrierRuntime, pair: &Pair) -> Posted {
        if !self.alive.load(Ordering::SeqCst) || self.denied.load(Ordering::SeqCst) {
            return Posted::default();
        }
        let out = match self.handoff.forward_take(pair.peer, TAKE_MAX).await {
            Ok(o) => o,
            Err(e) => {
                eprintln!("111 carrier: nothing taken: {e}");
                return Posted::default();
            }
        };
        let mut r = Posted {
            taken: out.len(),
            ..Posted::default()
        };
        if r.taken == 0 {
            return r;
        }
        let acks: Vec<Vec<u8>> = out
            .iter()
            .filter(|f| f.custody_seq.is_none())
            .map(|f| f.bytes.clone())
            .collect();
        let (outcomes, stopped) = self.carrier.post(pair, out).await;
        r.more = r.taken == TAKE_MAX && stopped.is_none();
        if let Some(e) = stopped {
            if e.token_refused() {
                self.denied.store(true, Ordering::SeqCst);
            }
            r.again = e.again();
            rt.checked(self, Err(e));
        }
        let mut acks = acks.into_iter();
        let mut unposted = Vec::new();
        for (seq, done) in outcomes {
            if done == ForwardDone::Taken {
                r.posted += 1;
            }
            match seq {
                Some(s) => {
                    if let Err(e) = self.handoff.forward_done(s, done).await {
                        eprintln!("111 carrier: a put's outcome was not recorded: {e}");
                    }
                }
                None => unposted.extend(acks.next().filter(|_| done == ForwardDone::Retry)),
            }
        }
        if !unposted.is_empty() {
            if let Err(e) = self.handoff.forward_unposted(pair.peer, unposted).await {
                eprintln!("111 carrier: acks not posted and not kept: {e}");
            }
        }
        r
    }
}

async fn run_queue(rt: Arc<CarrierRuntime>, b: Arc<Built>) {
    loop {
        let q = std::mem::take(&mut *lock(&b.queue));
        if q.is_empty() || !b.alive.load(Ordering::SeqCst) {
            b.running.store(false, Ordering::SeqCst);
            // a request that came after the take and before the store: run again (unless
            // another task took it)
            if lock(&b.queue).is_empty()
                || !b.alive.load(Ordering::SeqCst)
                || b.running.swap(true, Ordering::SeqCst)
            {
                return;
            }
            continue;
        }
        let _one = b.flush_lock.lock().await;
        let net = q.net;
        let before = b.carrier.stats().wire_bytes;
        let moved = rt.round(&b, q).await;
        if net {
            let sent = b.carrier.stats().wire_bytes > before;
            lock(&b.net_pace).ended(sent, moved);
            b.repaced.notify_one();
        }
    }
}

// ---------------------------------------------------------------- the driver

/// The whole `carrier` pairs of `s`, in `paired_hubs` order (none with the hub role off).
fn carrier_pairs_of(s: &FabricSettings) -> Vec<NodeId> {
    if !s.hub_role {
        return Vec::new();
    }
    s.paired_hubs
        .iter()
        .filter(|h| h.via == PairVia::Carrier && h.whole())
        .map(|h| h.node_id)
        .collect()
}

/// What woke the driver.
enum Step {
    Net(NetEvent),
    /// A change of the network has waited its time (`daemon/pace.rs`).
    NetWaited,
    Fabric(Result<FabricEvent, broadcast::error::RecvError>),
    /// New fabric settings (`FabricEvent::Settings`): the hold reads the pairs from them, since
    /// the daemon's persisted copy may not hold them yet when the event reaches this driver.
    Settings(Box<FabricSettings>),
    Held(Option<Result<HoldEvent, CarrierError>>),
    /// The 5B thread of a dropped stream ended: the pending hold opens.
    Released,
    /// [`Built::rehold`].
    Rehold,
    /// A wake after a `Retry` is due ([`Waits`]).
    Wake,
    /// The next wake moved.
    WaitsMoved,
}

async fn next_net(n: Option<&Subscription>) -> NetEvent {
    match n {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

/// The next wake; with none, no timer.
async fn next_wake(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

type Held = BoxStream<'static, Result<HoldEvent, CarrierError>>;

async fn next_held(h: &mut Option<Held>) -> Option<Result<HoldEvent, CarrierError>> {
    match h {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

/// The driver's 5B state.
#[derive(Default)]
struct Hold {
    stream: Option<Held>,
    /// The pair is assigned (`Built::held`) but the thread of a dropped stream, this carrier's or
    /// the one's before it, is still closing (one [`HoldSlot`]): the stream opens once it has
    /// ended ([`Step::Released`]).
    pending: bool,
    /// The server refused the token (401, 403): no hold until [`Step::Rehold`] or a rebuild.
    rejected: bool,
    /// The stream was dropped and its thread waits out a back-off or tries again ([`Hold::hurry`]).
    waiting: bool,
    /// Consecutive held deliveries the fabric did not take whole.
    failures: u32,
}

impl Hold {
    /// The address changed, or a person or a settings write asks: a stream that waits out its
    /// back-off (minutes, after a sign-in page) tries once now. The back-off goes on from where it
    /// was, so that who can change the address (`daemon/pace.rs`) buys one connection with it.
    fn hurry(&self, b: &Built) {
        if self.waiting {
            b.carrier.hurry();
        }
    }
}

/// 5B: hold the first whole `carrier` pair's stream unless it is held (or about to be) already;
/// none while a refusal holds (§6.1 rule 6, §12: the stream is carrier traffic too). The pair is
/// assigned under the flush lock: a round either ran before or reads the new mark, so no 5A
/// drain reads the held topic beside the stream (C13).
async fn start_hold(b: &Built, h: &mut Hold, settings: Option<&FabricSettings>) {
    if !b.five_b || h.rejected {
        return;
    }
    let Some(rt) = b.rt.upgrade() else { return };
    let pairs = match settings {
        Some(s) => carrier_pairs_of(s),
        None => b.carrier_pairs(),
    };
    let first = pairs.first().copied();
    rt.look(b).await;
    let want = first.filter(|_| rt.refusal_of(Some(b)).is_none());
    let active = (h.stream.is_some() || h.pending)
        .then(|| *lock(&b.held))
        .flatten();
    if want == active {
        if want.is_none() {
            *lock(&b.held) = None;
        }
        return;
    }
    let one = b.flush_lock.lock().await;
    h.stream = None;
    h.pending = false;
    h.waiting = false;
    *lock(&b.held) = None;
    let Some(peer) = want else {
        drop(one);
        save_held(b).await;
        relay::changed();
        return;
    };
    match b.pair(peer).await {
        Ok(p) => {
            *lock(&b.held) = Some(peer);
            if b.carrier.holding() {
                h.pending = true;
            } else {
                h.stream = Some(b.carrier.hold_owned(&p));
            }
        }
        Err(why) => {
            gateway::record_check(Err(why.to_string()));
            relay::changed();
        }
    }
}

/// Stop the 5B hold (a refusal; the stream ended): the pair runs as 5A until it is held again.
fn stop_hold(b: &Built, h: &mut Hold) {
    h.stream = None;
    h.pending = false;
    *lock(&b.held) = None;
}

/// What the held stream moved is saved when it ends: the next round may be hours away, and the 24 h of
/// the metered window start when the bytes are saved (§12).
async fn save_held(b: &Built) {
    if let Some(rt) = b.rt.upgrade() {
        rt.persist(b, &[]).await;
    }
}

/// What a change of the network does at once, however soon it comes, since it asks the server
/// nothing: the held stream may run over a metered link now.
async fn rule_hold(b: &Built, h: &mut Hold) {
    let Some(rt) = b.rt.upgrade() else { return };
    rt.look(b).await;
    if h.stream.is_some() && rt.refusal_of(Some(b)).is_some() {
        let one = b.flush_lock.lock().await;
        stop_hold(b, h);
        drop(one);
        save_held(b).await;
        relay::changed();
    }
}

/// The driver of one built carrier (module doc): it waits on the netlink subscription, the fabric's
/// events and, in 5B, the held stream; a timer is armed only while a change of the network waits or
/// a `Retry` is owed.
async fn drive(
    b: Arc<Built>,
    net: Option<Subscription>,
    mut events: broadcast::Receiver<FabricEvent>,
) {
    let mut h = Hold::default();
    let mut waits: Option<tokio::time::Instant> = None;
    start_hold(&b, &mut h, None).await;
    b.after_settings();
    loop {
        let wake = lock(&b.waits).next();
        let step = tokio::select! {
            ev = next_net(net.as_ref()) => Step::Net(ev),
            _ = async { tokio::time::sleep_until(waits.unwrap()).await }, if waits.is_some() => Step::NetWaited,
            _ = b.repaced.notified(), if waits.is_some() => Step::NetWaited,
            r = events.recv() => match r {
                Ok(FabricEvent::Settings(s)) => Step::Settings(Box::new(s)),
                r => Step::Fabric(r),
            },
            item = next_held(&mut h.stream) => Step::Held(item),
            _ = b.carrier.released(), if h.pending => Step::Released,
            _ = b.rehold.notified() => Step::Rehold,
            _ = next_wake(wake) => Step::Wake,
            _ = b.waits_moved.notified() => Step::WaitsMoved,
        };
        match step {
            Step::Net(NetEvent::Changed) | Step::NetWaited => {
                rule_hold(&b, &mut h).await;
                let left = clock::since_boot().and_then(|now| lock(&b.net_pace).ask(now));
                waits = left.map(|d| tokio::time::Instant::now() + d);
                if waits.is_none() {
                    h.hurry(&b);
                    // the hold first: the round then knows which pair the stream reads
                    start_hold(&b, &mut h, None).await;
                    b.request(Request::Net);
                }
            }
            Step::Net(NetEvent::Poll) => {
                start_hold(&b, &mut h, None).await;
                b.request(Request::Poll);
            }
            // netwatch logs a failed bind once; on Termux its poll follows (§3.4)
            Step::Net(NetEvent::Failed) => {}
            Step::Fabric(Ok(FabricEvent::Forward { target, .. })) => {
                if h.stream.is_none() && !h.pending {
                    start_hold(&b, &mut h, None).await;
                }
                if *lock(&b.held) == Some(target) {
                    b.request(Request::Post(target));
                } else {
                    b.request(Request::Pair(Some(target)));
                }
            }
            Step::Settings(s) => {
                let pairs = carrier_pairs_of(&s);
                b.set_wait(|w| w.keep(&pairs));
                start_hold(&b, &mut h, Some(&s)).await;
            }
            Step::Wake => {
                let due = lock(&b.waits).fire(Instant::now());
                for p in due {
                    b.request(Request::Wake(p));
                }
            }
            Step::WaitsMoved => {}
            Step::Rehold => {
                h.rejected = false;
                h.hurry(&b);
                start_hold(&b, &mut h, None).await;
                b.after_settings();
            }
            Step::Released => {
                h.pending = false;
                start_hold(&b, &mut h, None).await;
            }
            Step::Fabric(Ok(_)) => {}
            Step::Fabric(Err(broadcast::error::RecvError::Lagged(_))) => {
                b.request(Request::Pair(None));
            }
            Step::Fabric(Err(broadcast::error::RecvError::Closed)) => return,
            Step::Held(None) => {
                // ended: refused, or the metered budget spent; held again on the next event
                stop_hold(&b, &mut h);
                save_held(&b).await;
            }
            Step::Held(Some(first)) => held_step(&b, &mut h, first).await,
        }
    }
}

/// One 5B delivery (a drain boundary, one unit under the flush lock): the frames go to
/// `carrier_inbound`; the cursor commits only when the fabric took them all (C13). When it did
/// not, the cursor stays at the last commit and the stream is dropped and held again from there
/// once its thread has ended, so the frames not taken are read again (the L2 window drops the
/// ones that were); after a second such delivery in a row, the hold waits for the next event.
/// Past a refusal (the metered cap) the stream is dropped.
async fn held_step(b: &Arc<Built>, h: &mut Hold, first: Result<HoldEvent, CarrierError>) {
    let Some(peer) = *lock(&b.held) else {
        return;
    };
    let Some(rt) = b.rt.upgrade() else { return };
    let one = b.flush_lock.lock().await;
    let mut items = vec![first];
    let mut ended = false;
    while let Some(s) = h.stream.as_mut() {
        match s.next().now_or_never() {
            Some(Some(x)) => items.push(x),
            Some(None) => {
                ended = true;
                break;
            }
            None => break,
        }
    }
    let mut got = 0usize;
    let mut opened = false;
    let mut failed = false;
    for item in items {
        match item {
            Ok(HoldEvent::Opened) => {
                // §3.2 (b): a held stream's (re)connect is a check
                opened = true;
                h.waiting = false;
                rt.checked(b, Ok(()));
            }
            Ok(HoldEvent::Frame(frame)) => {
                if failed {
                    continue;
                }
                got += 1;
                if b.handoff.carrier_inbound(peer, frame).await.is_err() {
                    failed = true;
                }
            }
            Err(CarrierError::SinceMiss) => rt.repost(b, peer).await,
            Err(e) => {
                h.rejected |= e.token_refused();
                h.waiting = true;
                rt.checked(b, Err(e));
            }
        }
    }
    let pair = lock(&b.pairs).get(&peer).cloned();
    if failed {
        if let Some(p) = &pair {
            let _ = b.carrier.restore_cursor(p, b.carrier.cursor(p));
        }
        h.failures = h.failures.saturating_add(1);
        h.stream = None;
        if h.failures == 1 {
            h.pending = true;
        } else {
            stop_hold(b, h);
        }
    } else if got > 0 {
        h.failures = 0;
        rt.checked(b, Ok(()));
        if let Some(p) = &pair {
            b.carrier.commit_drain(p);
        }
    }
    if ended && !h.pending {
        stop_hold(b, h);
    }
    if h.stream.is_some() && rt.refusal_of(Some(b)).is_some() {
        stop_hold(b, h);
        relay::changed();
    }
    drop(one);
    if h.stream.is_none() {
        save_held(b).await;
    }
    // the answer to what came (acks owed, re-posts re-armed) and the cursor saved by that round; a
    // server that answers again gets what it is owed (its connections have their own back-off)
    if opened {
        b.request(Request::Post(peer));
    } else if got > 0 {
        b.request(Request::Drained(peer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_coalesces_and_flush_now_reposts() {
        let mut q = Queue::default();
        assert!(q.is_empty());
        q.add(Request::Pair(Some(NodeId::from([1; 32]))));
        q.add(Request::Pair(Some(NodeId::from([1; 32]))));
        assert_eq!(q.flush.len(), 1);
        assert!(!q.all && !q.repost);
        q.add(Request::Post(NodeId::from([2; 32])));
        assert_eq!(q.post.len(), 1);
        q.add(Request::Pair(None));
        q.add(Request::Poll);
        assert!(q.all && q.check && !q.through && !q.repost && !q.asked);
        q.add(Request::Net);
        assert!(q.through && !q.repost && !q.asked);
        let mut s = Queue::default();
        s.add(Request::Settings);
        assert!(s.all && s.through && !s.check && !s.repost && !s.asked);
        let mut d = Queue::default();
        d.add(Request::Drained(NodeId::from([3; 32])));
        assert!(!d.is_empty() && d.post.is_empty() && !d.all);
        q.add(Request::FlushNow);
        assert!(q.repost && q.asked);
        let mut c = Queue::default();
        c.add(Request::Check);
        assert!(c.all && c.through && c.check && !c.repost && c.asked);
    }

    /// §5.9 (lab S3): one wake a pair, doubling only when a wake was in vain, never before a
    /// `Retry-After`, and none left once dropped.
    #[test]
    fn a_retry_waits_longer_each_time_a_wake_was_in_vain() {
        let s = Duration::from_secs;
        let (p, bounds) = (NodeId::from([1; 32]), (s(5), s(60)));
        let mut now = Instant::now();
        let mut w = Waits::default();
        assert_eq!((w.next(), w.armed()), (None, 0), "nothing owed: no timer");
        w.arm(p, bounds, now, false);
        assert_eq!(w.next(), Some(now + s(5)));
        // an event's flush in between answered Retry too: the same wake
        w.arm(p, bounds, now + s(2), false);
        assert_eq!((w.next(), w.armed()), (Some(now + s(5)), 1));
        assert!(w.fire(now + s(4)).is_empty());
        for want in [10, 20, 40, 60, 60] {
            now = w.next().unwrap();
            assert_eq!(w.fire(now), [p]);
            assert_eq!((w.next(), w.fired(&p)), (None, true), "one shot");
            w.arm(p, bounds, now, false);
            assert_eq!(w.next(), Some(now + s(want)));
        }
        // the server's wait is the longer one, and no event is asked before it is over
        w.drop_wake(&p);
        w.close(p, now + s(90));
        w.arm(p, bounds, now, false);
        assert_eq!(w.next(), Some(now + s(90)));
        assert!(w.closed(&p, now + s(89)) && !w.closed(&p, now + s(90)));
        // it holds with no wake armed too (nothing owed yet, a metered link)
        w.drop_wake(&p);
        assert!(w.closed(&p, now + s(89)) && w.armed() == 0);
        w.open(&p);
        assert!(!w.closed(&p, now));
        // a shorter one does not shorten the back-off
        w.close(p, now + s(1));
        w.arm(p, bounds, now, false);
        assert_eq!(w.next(), Some(now + s(5)));
        assert!(!w.closed(&p, now + s(2)));
        w.drop_fired(&p);
        assert_eq!(w.armed(), 1, "armed since: stays");
        w.fire(now + s(5));
        w.drop_fired(&p);
        assert!(w.wakes.is_empty());
        w.keep(&[]);
        assert!(w.closed.is_empty());
        // an event held back stays a first try until its wake fired
        w.arm(p, bounds, now, true);
        w.arm(p, bounds, now, false);
        assert!(w.untried(&p) && w.due_later(&p));
        w.fire(now + s(5));
        assert!(w.untried(&p) && !w.due_later(&p));
        w.arm(p, bounds, now, false);
        assert!(!w.untried(&p));
    }

    #[test]
    fn the_check_reasons_are_fixed_sentences() {
        let cases = [
            CarrierError::Retry("ntfy: poll: https://x.example/abc failed".into()),
            CarrierError::Rejected("ntfy: 401 unauthorized"),
            CarrierError::Rejected("ntfy: 403 forbidden"),
            CarrierError::Rejected("ntfy: 413 message too large"),
            CarrierError::Rejected("ntfy: unexpected status"),
            CarrierError::SinceMiss,
            CarrierError::HandOff("fabric stopped".into()),
        ];
        for e in &cases {
            let r = reason(e);
            assert_eq!(gateway::scrub_reason(r), r, "{r}");
            assert!(!r.contains("x.example"));
        }
        assert_eq!(reason(&cases[1]), reason(&cases[2]));
    }
}
