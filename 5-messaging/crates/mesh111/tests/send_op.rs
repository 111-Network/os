//! Layer 9 §12.2, §23 L5 item 11, G23 (5): `Fabric::send_op`, the sender of
//! `AGENT_OP` and `PATCH`. Asserted:
//!
//! - the size gate on the `lossy` link: a 160 B profile refuses a request
//!   ("needs a longer link") and numbers, stores and seals nothing; a 233 B
//!   profile carries it in at most 16 signed fragments, to the last byte the
//!   gate allows; on `tcp-lan` an op is one signed frame or refused; an op
//!   that may be relayed is planned to fit a put to the hub as well;
//! - only the two kinds, to a contact, with a payload, and never while a
//!   restore is pending;
//! - the number, the content and the outbox rows are in the store (read on a
//!   connection of the store's own) before anything is sealed, all of them or
//!   none when it fails, and a kill loses neither the op nor its plan;
//! - `direct_only` at the wire: every frame the sender writes to its home hub
//!   crosses a [`Tap`] and is opened as the hub would. With no attributed
//!   link nothing is queued. An op whose link is lost before its ACK is
//!   found neither in a put to the hub, nor in the hub's mailbox, nor among
//!   the frames the hub owes a paired hub's carrier, over single and bulk
//!   retries, a new hub connection, a kill and a clean restart; it is sent
//!   again only on the recipient's own link once attributed, whole and once.
//!   In each case a message or a `PATCH` that may be relayed is found there;
//! - a dial that only claims the recipient carries no op, nor does the
//!   connection of a hub that passes on a packet of the recipient's, its own
//!   claim in place, never made or gone;
//! - ops that wait do not stop the messages after them, and are bounded; one
//!   asked for again while it waits is not queued twice;
//! - `RECEIPT_STRONG` is asked for when wanted, after a restart too;
//! - an own op is no part of the chat, nor loaded to list it.

mod common;

use std::error::Error;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use id111::keyset::NodeId;
use id111::seal::SealHeader;
use mesh111::contacts::{card_text, ROLE_ALWAYS_ON_HUB, ROLE_MAILBOX};
use mesh111::envelope::{
    blake2b_256, open_envelope, payload_budget, seal_envelope, FragPos, Inner, Kind, PeerKeys,
    Priority, DEST_HUB_ALONE_LEN, DEST_HUB_LEN, MAX_FRAGMENTS, MAX_PACKET_LEN,
};
use mesh111::fabric::{
    Consumer, ContactPatch, Fabric, FabricError, FabricEvent, FabricSettings, HomeHub, OpError,
    PairRole, PairVia, PairedHub, StateCounts, MAX_WAITING_OPS,
};
use mesh111::frag::CUSTODY_WRAP;
use mesh111::ids::{MsgId, MsgSeq};
use mesh111::keys::StoreKey;
use mesh111::link::lossy::{self, EndSpec, LossyConfig};
use mesh111::link::tcp_lan::{
    encode_frame, read_frame, read_hello, TcpLan, HELLO, T_ANNOUNCE, T_SEALED,
};
use mesh111::link::{Dialer, Frame, FrameType, Link, LinkId, LinkKind, PathProfile, PeerAddr};
use mesh111::mailbox::decode_put;
use mesh111::outbox::MessageBody;
use mesh111::sealer::{Direction, Freshness, Key32, Sealer, SealerError};
use mesh111::store::{Class, Dir, MessageRow, MsgState, NewMessage, OpenParams, Store};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

const T: Duration = Duration::from_secs(10);
/// How long the wire is watched for a frame that must not come.
const QUIET: Duration = Duration::from_millis(300);

/// A request of the size §12.1 estimates.
fn request() -> Vec<u8> {
    (0..600u32).map(|i| (i % 251) as u8).collect()
}

fn keys(i: &Ident) -> PeerKeys {
    PeerKeys {
        node_id: i.id(),
        enc_pubkey: i.enc(),
    }
}

/// Every packet in `packets` that `who` can open as one from `from`.
fn read_as<'a>(
    packets: impl IntoIterator<Item = &'a Vec<u8>>,
    who: &Ident,
    from: &Ident,
) -> Vec<Inner> {
    let k = keys(from);
    packets
        .into_iter()
        .filter_map(|p| open_envelope(who, p, &|_| vec![k]).ok())
        .map(|o| o.inner)
        .collect()
}

/// `(kind, msg_id, attributed, body)`, as a consumer was given them.
type Call = (Kind, MsgId, bool, Vec<u8>);

/// A consumer that logs its calls.
#[derive(Default)]
struct Rec(Mutex<Vec<Call>>);

impl Rec {
    fn calls(&self) -> Vec<Call> {
        self.0.lock().unwrap().clone()
    }
}

impl Consumer for Rec {
    fn consume(
        &self,
        kind: Kind,
        msg_id: &MsgId,
        attributed: bool,
        body: &[u8],
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        let call = (kind, *msg_id, attributed, body.to_vec());
        self.0.lock().unwrap().push(call);
        Ok(())
    }
}

/// `f` hands both op kinds to a new [`Rec`].
async fn record(f: &Fabric) -> Arc<Rec> {
    let rec = Arc::new(Rec::default());
    for kind in [Kind::AgentOp, Kind::Patch] {
        f.set_consumer(kind, rec.clone()).await.expect("registered");
    }
    rec
}

/// `f`'s own rows of an op kind to `peer`, oldest first.
async fn ops(f: &Fabric, peer: NodeId) -> Vec<MessageRow> {
    let p = peer.to_bytes();
    let mut rows = f
        .with_store(move |s| s.messages_newest(&p, 1_000))
        .await
        .unwrap()
        .unwrap();
    rows.retain(|r| r.dir == Dir::Own && r.kind != Kind::Msg.byte());
    rows
}

/// What a refused op must leave as it was: message rows, un-ACKed outbox
/// peers and the next number to `peer`.
async fn owed(f: &Fabric, peer: NodeId) -> (u64, usize, Option<u64>) {
    let p = peer.to_bytes();
    f.with_store(move |s| {
        (
            s.message_count().unwrap(),
            s.outbox_peers().unwrap().len(),
            s.peek_next_n(&p, 0).unwrap().map(|q| q.n),
        )
    })
    .await
    .unwrap()
}

/// The next `msg_seq` `f` gives `peer` (one was given before).
async fn next_seq(f: &Fabric, peer: NodeId) -> MsgSeq {
    let p = peer.to_bytes();
    let q = f
        .with_store(move |s| s.peek_next_n(&p, 0))
        .await
        .unwrap()
        .unwrap()
        .expect("a message went before");
    MsgSeq::new(q.epoch, u32::try_from(q.n).unwrap())
}

async fn attributed(f: &Fabric, peer: NodeId) -> bool {
    f.attributed_on(peer).await.unwrap().is_some()
}

/// A killed process: the store is not closed, and nothing runs after.
async fn kill(f: &Fabric) {
    f.abort();
    until(10, || async { f.status().await.is_err().then_some(()) }).await;
}

/// Returns once `f` has sealed and written what it had to for every event
/// and call before this one: a tick emits its events last, and the second
/// mark's event cannot be older than the first mark's tick.
async fn settle(f: &Fabric) {
    let who = f.contacts().await.unwrap()[0].node_id;
    for _ in 0..2 {
        let mut events = f.subscribe();
        let mark = ContactPatch {
            pinned: Some(false),
            ..ContactPatch::default()
        };
        f.patch_contact(who, mark).await.unwrap();
        while !matches!(
            events.recv().await,
            Ok(FabricEvent::Contact { .. }) | Err(_)
        ) {}
    }
}

// -- the size gate ----------------------------------------------------------

/// `ada` and `ben`, contacts over a `lossy` link of `mtu` bytes that a first
/// message attributed on both ends; `ben` records what he consumes.
struct Pair {
    ada: Arc<Ident>,
    ben: Arc<Ident>,
    fa: Fabric,
    rec: Arc<Rec>,
    _fb: Fabric,
    _d: Dirs,
}

fn lossy(mtu: u16) -> LossyConfig {
    LossyConfig {
        profile: PathProfile {
            mtu_bytes: mtu,
            ..PathProfile::unknown()
        },
        ..LossyConfig::default()
    }
}

async fn over_lossy(mtu: u16) -> Pair {
    let d = Dirs::new();
    let (ada, ben) = (Ident::new("ada", 0), Ident::new("ben", 0));
    let fa = start(&ada, &d.node("ada"), FabricSettings::default());
    let fb = start(&ben, &d.node("ben"), FabricSettings::default());
    let rec = record(&fb).await;
    exchange_cards(&fa, &fb).await;
    lossy_pair((&fa, &ada), (&fb, &ben), lossy(mtu), lossy(mtu)).await;
    let id = fa.send(ben.id(), "hello", None).await.expect("queued");
    until_state(&fa, id, MsgState::Delivered, 10).await;
    assert!(attributed(&fa, ben.id()).await, "ben answered on the link");
    Pair {
        ada,
        ben,
        fa,
        rec,
        _fb: fb,
        _d: d,
    }
}

/// The sum of 16 signed fragments' budgets at the next number, summed here.
async fn sixteen(p: &Pair, mtu: usize) -> usize {
    let seq = next_seq(&p.fa, p.ben.id()).await;
    let part = |idx| {
        let frag = FragPos {
            idx,
            count: MAX_FRAGMENTS,
        };
        payload_budget(mtu, false, seq, Some(frag), true).expect("a budget")
    };
    (0..MAX_FRAGMENTS).map(part).sum()
}

/// `len` bytes sent as an op of `kind` arrive whole, once, under the
/// `msg_id` the sender was given; the packets sealed for them.
async fn arrives(p: &Pair, kind: Kind, len: usize, direct_only: bool) -> Vec<Vec<u8>> {
    let before = (
        p.ada.sealed_to(&p.ben.enc()).len(),
        p.rec.calls().len(),
        ops(&p.fa, p.ben.id()).await.len(),
    );
    let payload: Vec<u8> = (0..len).map(|i| (i % 241) as u8).collect();
    let id =
        p.fa.send_op(p.ben.id(), kind, payload.clone(), false, direct_only)
            .await
            .expect("sent");
    let row = ops(&p.fa, p.ben.id()).await[before.2].id;
    until_state(&p.fa, row, MsgState::Delivered, 10).await;
    let calls = p.rec.calls();
    assert_eq!(calls.len(), before.1 + 1, "consumed once");
    assert_eq!(calls[before.1], (kind, id, true, payload));
    let sealed = p.ada.sealed_to(&p.ben.enc()).split_off(before.0);
    let mut of_op = read_as(&sealed, &p.ben, &p.ada);
    of_op.retain(|i| i.kind == kind);
    assert!(!of_op.is_empty());
    assert!(of_op.iter().all(|i| i.signed && i.seq == id.seq()));
    sealed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_160_byte_profile_refuses_a_request_and_seals_nothing() {
    let p = over_lossy(160).await;
    let max = sixteen(&p, 160).await;
    assert_eq!(max, 16 * 6, "6 B a fragment, no shim on this link");
    settle(&p.fa).await;
    let before = (
        p.ada.sealed_to(&p.ben.enc()).len(),
        owed(&p.fa, p.ben.id()).await,
    );
    for len in [600, max + 1] {
        let err =
            p.fa.send_op(p.ben.id(), Kind::AgentOp, vec![7; len], false, true)
                .await
                .expect_err("too long for the link");
        assert!(err.to_string().starts_with("needs a longer link"), "{err}");
        let got = match err {
            OpError::NeedsLongerLink { len, max } => (len, max),
            e => panic!("{e:?}"),
        };
        assert_eq!(got, (len, max));
    }
    settle(&p.fa).await;
    let after = (
        p.ada.sealed_to(&p.ben.enc()).len(),
        owed(&p.fa, p.ben.id()).await,
    );
    assert_eq!(after, before, "nothing numbered, stored or sealed");
    arrives(&p, Kind::AgentOp, max, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_233_byte_profile_carries_a_request_in_16_signed_fragments() {
    let p = over_lossy(233).await;
    let frames = arrives(&p, Kind::AgentOp, 600, true).await;
    assert!(frames.iter().all(|f| f.len() <= 233));
    // One frame while it fits one, to the byte.
    let whole = payload_budget(233, false, next_seq(&p.fa, p.ben.id()).await, None, true).unwrap();
    for (len, fragmented) in [(whole, false), (whole + 1, true)] {
        let sealed = arrives(&p, Kind::Patch, len, true).await;
        let inners = read_as(&sealed, &p.ben, &p.ada);
        let mut parts = inners.iter().filter(|i| i.kind == Kind::Patch);
        assert!(parts.all(|i| i.frag.is_some() == fragmented), "{len} B");
    }
    // To the last byte of 16 fragments, and not one more.
    let max = sixteen(&p, 233).await;
    assert!((1_100..1_400).contains(&max), "about 1.2 KB: {max}");
    arrives(&p, Kind::Patch, max, true).await;
    let sealed = p.ada.sealed_to(&p.ben.enc()).len();
    let err =
        p.fa.send_op(p.ben.id(), Kind::Patch, vec![1; max + 1], false, true)
            .await;
    assert!(matches!(err, Err(OpError::NeedsLongerLink { .. })));
    settle(&p.fa).await;
    assert_eq!(p.ada.sealed_to(&p.ben.enc()).len(), sealed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tcp_lan_op_is_one_signed_frame_or_refused() {
    let d = Dirs::new();
    let line = Line::new(&d, None).await;
    line.meet().await;
    let seq = next_seq(&line.m.f, line.p.id()).await;
    let max = payload_budget(MAX_PACKET_LEN, false, seq, None, true).unwrap();
    assert!((65_300..65_445).contains(&max), "below the unsigned bound");
    let send = |len: usize| {
        line.m
            .f
            .send_op(line.p.id(), Kind::Patch, vec![9; len], false, true)
    };
    match send(max + 1).await {
        Err(OpError::NeedsLongerLink { len, max: m }) => assert_eq!((len, m), (max + 1, max)),
        other => panic!("{other:?}"),
    }
    assert!(ops(&line.m.f, line.p.id()).await.is_empty(), "none stored");
    assert!(line.ops_on_line().is_empty(), "none on the wire");
    let id = send(max).await.expect("one frame");
    until(10, || async {
        (line.rec.calls() == [(Kind::Patch, id, true, vec![9; max])]).then_some(())
    })
    .await;
    let on_line = line.ops_on_line();
    assert_eq!(on_line.len(), 1);
    assert!(on_line[0].signed && on_line[0].frag.is_none());
}

/// What a put adds around its item, the dest's hint included.
const WRAP: usize = CUSTODY_WRAP + DEST_HUB_ALONE_LEN;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_op_that_may_be_relayed_is_planned_for_the_hub_too() {
    // Connected to its recipient, on a link the wrap leaves room on.
    let p = over_lossy(500).await;
    let sealed = arrives(&p, Kind::Patch, 2_000, false).await;
    assert!(
        sealed.iter().all(|f| f.len() <= 500 - WRAP),
        "each fits a put"
    );
    let whole = arrives(&p, Kind::Patch, 300, true).await;
    assert!(
        whole.iter().any(|f| f.len() > 500 - WRAP),
        "a direct one is not"
    );
    // On one it leaves none on, it goes to its recipient all the same.
    let p = over_lossy(233).await;
    arrives(&p, Kind::Patch, 600, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_longest_relayable_op_goes_by_the_hub_when_its_link_goes() {
    let d = Dirs::new();
    let line = Line::new(&d, Some(false)).await;
    line.meet().await;
    let (f, pia) = (&line.m.f, line.p.id());
    let seq = next_seq(f, pia).await;
    let budget = |mtu| payload_budget(mtu, false, seq, None, true).unwrap();
    let max = budget(MAX_PACKET_LEN - WRAP);
    for len in [max + 1, budget(MAX_PACKET_LEN)] {
        match f
            .send_op(pia, Kind::Patch, vec![9; len], false, false)
            .await
        {
            Err(OpError::NeedsLongerLink { max: m, .. }) => assert_eq!(m, max),
            other => panic!("{len} B: {other:?}"),
        }
    }
    line.wire.set_dead(true);
    let id = f
        .send_op(pia, Kind::Patch, vec![9; max], false, false)
        .await
        .expect("fits both");
    until(10, || async {
        (line.ops_on_line().len() == 1).then_some(())
    })
    .await;
    line.wire.set_open(false);
    let whole = [(Kind::Patch, id, false, vec![9; max])];
    until(10, || async { (line.rec.calls() == whole).then_some(()) }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_op_with_a_payload_to_a_contact_is_sent() {
    let d = Dirs::new();
    let line = Line::new(&d, None).await;
    line.meet().await;
    let (f, p) = (&line.m.f, line.p.id());
    let before = owed(f, p).await;
    let invalid = |r: Result<MsgId, OpError>| {
        matches!(r, Err(OpError::Fabric(FabricError::Invalid(_)))).then_some(())
    };
    for kind in Kind::ALL {
        if matches!(kind, Kind::AgentOp | Kind::Patch) {
            continue;
        }
        let r = f.send_op(p, kind, vec![1], false, true).await;
        invalid(r).unwrap_or_else(|| panic!("{kind:?} is no op"));
    }
    for kind in [Kind::AgentOp, Kind::Patch] {
        invalid(f.send_op(p, kind, Vec::new(), false, true).await).expect("empty");
        let own = line.m.ident.id();
        invalid(f.send_op(own, kind, vec![1], false, true).await).expect("itself");
        for direct_only in [true, false] {
            let r = f
                .send_op(NodeId::from([0x77; 32]), kind, vec![1], false, direct_only)
                .await;
            assert!(
                matches!(r, Err(OpError::Fabric(FabricError::NotFound))),
                "{r:?}"
            );
        }
    }
    assert_eq!(owed(f, p).await, before);

    // A store that waits for its restore numbers nothing (L5 §4).
    let ident = Ident::new("restoring", 0);
    ident.set_restore_pending(true);
    let f = start(&ident, &d.node("restoring"), FabricSettings::default());
    let card = card_text(&line.p.ident.announce_bytes());
    f.add_contact_card(&card).await.unwrap();
    let r = f.send_op(p, Kind::Patch, vec![1], false, false).await;
    assert!(
        matches!(r, Err(OpError::Fabric(FabricError::RestorePending))),
        "{r:?}"
    );
}

// -- commit before seal -----------------------------------------------------

/// The store of `ident` in `dir`, on a connection of its own.
fn raw_store(ident: &Ident, dir: &Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(dir.join("store.db")).expect("open");
    let key = blake2b_256(&[b"f1-key", ident.id().as_bytes()]);
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    conn.execute_batch(&format!(
        "PRAGMA key = \"x'{hex}'\"; PRAGMA cipher_compatibility = 4;"
    ))
    .expect("key");
    conn
}

/// `ident`'s sealer; at every seal it reads how many own ops and outbox
/// fragments the fabric's store has committed.
struct Witness {
    ident: Arc<Ident>,
    store: PathBuf,
    seen: Mutex<Vec<(i64, i64)>>,
}

impl Witness {
    fn committed(&self) -> (i64, i64) {
        let conn = raw_store(&self.ident, &self.store);
        let count = |sql| conn.query_row(sql, [], |r| r.get(0)).expect("count");
        (
            count("SELECT count(*) FROM messages WHERE dir = 0 AND kind IN (16, 19)"),
            count(
                "SELECT count(*) FROM outbox o JOIN messages m ON m.id = o.message_id
                 WHERE m.kind IN (16, 19)",
            ),
        )
    }
}

impl Sealer for Witness {
    fn node_id(&self) -> NodeId {
        self.ident.node_id()
    }
    fn own_announce(&self) -> Vec<u8> {
        self.ident.own_announce()
    }
    fn seal_payload(
        &self,
        to: &Key32,
        header: &SealHeader,
        inner: &mut dyn FnMut(&Key32) -> Vec<u8>,
    ) -> Result<Vec<u8>, SealerError> {
        self.seen.lock().unwrap().push(self.committed());
        self.ident.seal_payload(to, header, inner)
    }
    fn open_payload(&self, packet: &[u8]) -> Result<(SealHeader, Key32, Vec<u8>), SealerError> {
        self.ident.open_payload(packet)
    }
    fn pair_key(&self, peer: &Key32, direction: Direction) -> Result<Key32, SealerError> {
        self.ident.pair_key(peer, direction)
    }
    fn forget_pair_key(&self, peer: &Key32) {
        self.ident.forget_pair_key(peer);
    }
    fn sign(&self, tag: &[u8], msg: &[u8]) -> [u8; 64] {
        self.ident.sign(tag, msg)
    }
    fn next_send_counter(&self, peer: &NodeId) -> Result<u64, SealerError> {
        self.ident.next_send_counter(peer)
    }
    fn observe_counter(&self, peer: &NodeId, counter: u64) -> Result<Freshness, SealerError> {
        self.ident.observe_counter(peer, counter)
    }
    fn observe_stranger(&self, peer: &NodeId, counter: u64) -> Result<Freshness, SealerError> {
        self.ident.observe_stranger(peer, counter)
    }
    fn next_stranger_counter(&self, peer: &NodeId) -> Result<u64, SealerError> {
        self.ident.next_stranger_counter(peer)
    }
    fn keep_counters(&self, keep: std::collections::HashSet<NodeId>) {
        self.ident.keep_counters(keep);
    }
    fn received_high(&self, peer: &NodeId) -> Option<u64> {
        self.ident.received_high(peer)
    }
    fn next_announce_counter(&self) -> Result<u64, SealerError> {
        self.ident.next_announce_counter()
    }
    fn announce_last(&self) -> u64 {
        self.ident.announce_last()
    }
    fn random(&self, out: &mut [u8]) -> Result<(), SealerError> {
        self.ident.random(out)
    }
    fn store_secret(&self) -> Result<Key32, SealerError> {
        self.ident.store_secret()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_op_is_committed_whole_before_it_is_sealed() {
    let d = Dirs::new();
    let (ada, ben) = (Ident::new("ada", 0), Ident::new("ben", 0));
    let dir = d.node("ada");
    let key = StoreKey::from_bytes(blake2b_256(&[b"f1-key", ada.id().as_bytes()]));
    let params = OpenParams {
        announce_last: ada.announce_last(),
        restore_floor_set: false,
    };
    let (store, decision) = Store::open(&dir, &key, &params).expect("store");
    let w = Arc::new(Witness {
        ident: ada.clone(),
        store: dir,
        seen: Mutex::default(),
    });
    let fa = Fabric::start(w.clone(), store, decision, FabricSettings::default()).expect("fabric");
    let fb = start(&ben, &d.node("ben"), FabricSettings::default());
    let rec = record(&fb).await;
    exchange_cards(&fa, &fb).await;
    lossy_pair((&fa, &ada), (&fb, &ben), lossy(233), lossy(233)).await;
    let id = fa.send(ben.id(), "hello", None).await.unwrap();
    until_state(&fa, id, MsgState::Delivered, 10).await;
    settle(&fa).await;
    w.seen.lock().unwrap().clear();
    fa.send_op(ben.id(), Kind::AgentOp, request(), false, true)
        .await
        .expect("sent");
    until(10, || async { (rec.calls().len() == 1).then_some(()) }).await;
    let seen = w.seen.lock().unwrap().clone();
    assert!(seen.len() >= 8, "a frame a fragment: {seen:?}");
    let frags = seen[0].1;
    assert!((8..=16).contains(&frags), "{seen:?}");
    assert_eq!(seen[0], (1, frags), "the row and every fragment");
    assert!(seen.iter().all(|s| s.0 == 1), "{seen:?}");
}

/// A kill while half the op has arrived, its outbox rows then gone too: the
/// next start plans the op as it was planned (its fragments met at `ben` have
/// to fit together), not as a message on the link of the moment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_keeps_the_op_and_its_plan() {
    let d = Dirs::new();
    let (ada, ben) = (Ident::new("ada", 0), Ident::new("ben", 0));
    let start = |i, name| start(i, &d.node(name), FabricSettings::default());
    let (fa, fb) = (start(&ada, "ada"), start(&ben, "ben"));
    exchange_cards(&fa, &fb).await;
    let (end, _) = lossy_pair((&fa, &ada), (&fb, &ben), lossy(233), lossy(233)).await;
    let id = fa.send(ben.id(), "hello", None).await.unwrap();
    until_state(&fa, id, MsgState::Delivered, 10).await;
    settle(&fa).await;
    // Two fragments arrive, the rest are lost.
    let sent = AtomicU32::new(0);
    end.set_filter(Some(Arc::new(move |_: &Frame| {
        sent.fetch_add(1, Ordering::SeqCst) >= 2
    })));
    let id = fa
        .send_op(ben.id(), Kind::AgentOp, request(), true, true)
        .await
        .expect("sent");
    let frames = |from: usize| {
        let mut v = read_as(&ada.sealed_to(&ben.enc())[from..], &ben, &ada);
        v.retain(|i| i.kind == Kind::AgentOp);
        v
    };
    let counts = |v: &[Inner]| -> Vec<u8> {
        let mut c: Vec<u8> = v
            .iter()
            .map(|i| i.frag.expect("a fragment").count)
            .collect();
        c.dedup();
        c
    };
    settle(&fa).await;
    let first = counts(&frames(0));
    kill(&fa).await;
    fb.shutdown().await.expect("a clean stop");
    let sql = "DELETE FROM outbox WHERE message_id IN (SELECT id FROM messages WHERE kind = 16)";
    let gone = raw_store(&ada, &d.node("ada")).execute(sql, []);
    assert_eq!(gone.unwrap(), usize::from(first[0]));

    let sealed = ada.sealed_to(&ben.enc()).len();
    let (fa, fb) = (start(&ada, "ada"), start(&ben, "ben"));
    let rec = record(&fb).await;
    lossy_pair((&fa, &ada), (&fb, &ben), lossy(233), lossy(233)).await;
    fa.send(ben.id(), "again", None).await.unwrap();
    until(10, || async { (rec.calls().len() == 1).then_some(()) }).await;
    assert_eq!(rec.calls(), [(Kind::AgentOp, id, true, request())]);
    let again = frames(sealed);
    assert_eq!(counts(&again), first, "the same plan");
    assert!(again.iter().all(|i| i.receipt_strong), "the same terms");
}

/// A store that fails after the number and before the last outbox row (a full
/// disk) keeps nothing of the op, so asking again does not double it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_op_the_store_cannot_take_whole_leaves_nothing() {
    let d = Dirs::new();
    let line = Line::new(&d, None).await;
    line.meet().await;
    let (f, pia) = (&line.m.f, line.p.id());
    let before = owed(f, pia).await;
    let raw = raw_store(&line.m.ident, &line.m.dir);
    raw.execute_batch(
        "CREATE TRIGGER no_room BEFORE INSERT ON outbox
         BEGIN SELECT RAISE(ABORT, 'no room'); END;",
    )
    .unwrap();
    for direct_only in [true, false] {
        let r = f
            .send_op(pia, Kind::Patch, FIX.to_vec(), false, direct_only)
            .await;
        assert!(
            matches!(r, Err(OpError::Fabric(FabricError::Store(_)))),
            "{r:?}"
        );
        assert_eq!(owed(f, pia).await, before, "neither row nor number");
    }
    raw.execute_batch("DROP TRIGGER no_room;").unwrap();
    let id = f
        .send_op(pia, Kind::Patch, FIX.to_vec(), false, true)
        .await
        .expect("room again");
    assert_eq!(Some(u64::from(id.seq().n)), before.2);
    until(10, || async {
        (!line.rec.calls().is_empty()).then_some(())
    })
    .await;
    settle(f).await;
    assert_eq!(line.rec.calls(), [(Kind::Patch, id, true, FIX.to_vec())]);
}

// -- the wire ---------------------------------------------------------------

/// A `tcp-lan` relay in front of a listener: it passes both directions on
/// frame by frame and keeps every sealed packet the dialing side wrote.
struct Tap {
    addr: SocketAddr,
    /// The dialer's sealed packets, oldest first.
    log: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Sealed packets are logged and dropped, both ways.
    dead: Arc<AtomicBool>,
    /// New connections are taken.
    open: Arc<AtomicBool>,
    cut: watch::Sender<u32>,
}

impl Tap {
    async fn to(target: SocketAddr) -> Tap {
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let (cut, cuts) = watch::channel(0);
        let tap = Tap {
            addr: l.local_addr().unwrap(),
            log: Arc::default(),
            dead: Arc::default(),
            open: Arc::new(AtomicBool::new(true)),
            cut,
        };
        let (log, dead, open) = (tap.log.clone(), tap.dead.clone(), tap.open.clone());
        tokio::spawn(async move {
            while let Ok((near, _)) = l.accept().await {
                if !open.load(Ordering::SeqCst) {
                    continue;
                }
                let Ok(far) = TcpStream::connect(target).await else {
                    continue;
                };
                let (nr, nw) = near.into_split();
                let (fr, fw) = far.into_split();
                let up = pass(nr, fw, dead.clone(), Some(log.clone()));
                let down = pass(fr, nw, dead.clone(), None);
                let mut cuts = cuts.clone();
                cuts.mark_unchanged();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = up => {}
                        _ = down => {}
                        _ = cuts.changed() => {}
                    }
                });
            }
        });
        tap
    }

    /// Drop every connection.
    fn cut(&self) {
        self.cut.send_modify(|n| *n += 1);
    }

    /// Take connections, or drop those there are and refuse new ones.
    fn set_open(&self, open: bool) {
        self.open.store(open, Ordering::SeqCst);
        if !open {
            self.cut();
        }
    }

    fn set_dead(&self, dead: bool) {
        self.dead.store(dead, Ordering::SeqCst);
    }

    fn packets(&self) -> Vec<Vec<u8>> {
        self.log.lock().unwrap().clone()
    }
}

/// One direction of a [`Tap`]'s connection.
async fn pass(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    dead: Arc<AtomicBool>,
    log: Option<Arc<Mutex<Vec<Vec<u8>>>>>,
) -> Option<()> {
    read_hello(&mut from).await.ok()?;
    to.write_all(&HELLO).await.ok()?;
    loop {
        let (ty, body) = read_frame(&mut from).await.ok()?;
        if ty == T_SEALED {
            if let Some(log) = &log {
                log.lock().unwrap().push(body.clone());
            }
            if dead.load(Ordering::SeqCst) {
                continue;
            }
        }
        to.write_all(&encode_frame(ty, &body).ok()?).await.ok()?;
    }
}

/// A node on `tcp-lan`, listening, that can dial.
struct Node {
    ident: Arc<Ident>,
    f: Fabric,
    t: TcpLan,
    addr: SocketAddr,
    dir: PathBuf,
}

impl Node {
    async fn start(ident: &Arc<Ident>, dir: &Path, settings: FabricSettings) -> Node {
        let f = start(ident, dir, settings);
        let t = tcp(&f, ident, "tcp");
        add_tcp(&f, &t, true).await;
        let addr = listen(&t, 0).await;
        Node {
            ident: ident.clone(),
            f,
            t,
            addr,
            dir: dir.to_owned(),
        }
    }

    fn id(&self) -> NodeId {
        self.ident.id()
    }
}

/// `mia`'s home hub, reached through a tap.
struct Hub {
    node: Node,
    tap: Tap,
    /// The hub it is paired with over its carrier.
    far: Option<Arc<Ident>>,
}

/// `mia` (a member of `hub`, when there is one) and `pia`, whom she dials
/// through the tap `wire`; contacts. With a `far` hub `pia` is on that hub's
/// island, else she is a member of `hub` too.
struct Line {
    hub: Option<Hub>,
    m: Node,
    p: Node,
    wire: Tap,
    rec: Arc<Rec>,
}

impl Line {
    async fn new(d: &Dirs, far: Option<bool>) -> Line {
        let hub = match far {
            None => None,
            Some(far) => Some(Hub::start(d, far).await),
        };
        let hint = hub.as_ref().and_then(|h| h.far.as_ref()).map(|f| f.id());
        let mut app = appdata(0);
        app.extend(hint.iter().flat_map(|h| &h.as_bytes()[..DEST_HUB_LEN]));
        let settings = FabricSettings::default;
        let m = Node::start(&Ident::new("mia", 0), &d.node("mia"), settings()).await;
        let pia = Ident::with_appdata("pia", app);
        let p = Node::start(&pia, &d.node("pia"), settings()).await;
        let rec = record(&p.f).await;
        if let Some(h) = &hub {
            h.enroll(&m, h.tap.addr).await;
            if h.far.is_none() {
                h.enroll(&p, h.node.addr).await;
            }
        }
        exchange_cards(&m.f, &p.f).await;
        let wire = Tap::to(p.addr).await;
        Line {
            hub,
            m,
            p,
            wire,
            rec,
        }
    }

    /// `mia` dials `pia` and writes to her until she has answered on that
    /// connection, which attributes it to her, and has every message.
    async fn meet(&self) {
        let (m, pia) = (&self.m, self.p.id());
        m.t.maintain(self.wire.addr, Some(pia));
        let mut hellos = Vec::new();
        while !attributed(&m.f, pia).await {
            assert!(hellos.len() < 100, "no answer");
            hellos.push(m.f.send(pia, "hello", None).await.unwrap());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for id in hellos {
            until_state(&m.f, id, MsgState::Delivered, 10).await;
        }
    }

    /// `mia` stopped (cleanly, or killed) and started again on the same store
    /// and identity.
    async fn again(&self, clean: bool) -> Node {
        let (m, hub) = (&self.m, self.hub.as_ref().expect("a hub"));
        if clean {
            m.f.shutdown().await.expect("a clean stop");
        } else {
            kill(&m.f).await;
        }
        m.t.shutdown();
        let settings = FabricSettings {
            home_hub: Some(HomeHub {
                node_id: hub.node.id(),
                address: None,
            }),
            ..FabricSettings::default()
        };
        let m = Node::start(&m.ident, &m.dir, settings).await;
        m.t.maintain(hub.tap.addr, Some(hub.node.id()));
        until(10, || async {
            attributed(&m.f, hub.node.id()).await.then_some(())
        })
        .await;
        m
    }

    /// The op frames `mia` wrote on her connections to `pia`, as she reads
    /// them.
    fn ops_on_line(&self) -> Vec<Inner> {
        let mut v = read_as(&self.wire.packets(), &self.p.ident, &self.m.ident);
        v.retain(|i| matches!(i.kind, Kind::AgentOp | Kind::Patch));
        v
    }
}

impl Hub {
    async fn start(d: &Dirs, far: bool) -> Hub {
        let far = far.then(|| Ident::new("far", ROLE_MAILBOX | ROLE_ALWAYS_ON_HUB));
        let ident = Ident::new("hub", ROLE_MAILBOX | ROLE_ALWAYS_ON_HUB);
        let mut settings = hub_settings();
        settings.paired_hubs.extend(far.iter().map(|f| PairedHub {
            node_id: f.id(),
            role: PairRole::Peer,
            via: PairVia::Carrier,
            ours: true,
            theirs: true,
        }));
        let node = Node::start(&ident, &d.node("hub"), settings).await;
        if let Some(f) = &far {
            node.f
                .add_contact_card(&card_text(&f.announce_bytes()))
                .await
                .unwrap();
            node.f.set_carrier_max_frame(Some(3_068)).await.unwrap();
        }
        let tap = Tap::to(node.addr).await;
        Hub { node, tap, far }
    }

    async fn enroll(&self, m: &Node, at: SocketAddr) {
        let offer = self.node.f.offer(Some(at)).await.expect("offer");
        tokio::time::timeout(T, m.f.enroll(at, &offer.code, Some(offer.card.as_str())))
            .await
            .expect("in time")
            .expect("enrolled");
    }

    /// Every payload for `to` that `from` wrote on her connections to this
    /// hub, inside a `CUSTODY_PUT` or bare. Every sealed frame there is
    /// opened: one that neither the hub nor `to` can read fails the test.
    fn handed(&self, from: &Ident, to: &Ident) -> Vec<(Kind, Vec<u8>)> {
        let mut out = Vec::new();
        for pkt in self.tap.packets() {
            let Some(outer) = read_as([&pkt], &self.node.ident, from).pop() else {
                let bare = read_as([&pkt], to, from).pop().expect("readable");
                out.push((bare.kind, bare.payload));
                continue;
            };
            if outer.kind == Kind::CustodyPut {
                let (dest, item) = decode_put(&outer.payload).expect("a put");
                assert_eq!(dest, to.id());
                let item = read_as([&item.to_vec()], to, from).pop().expect("readable");
                out.push((item.kind, item.payload));
            }
        }
        out
    }

    /// What this hub holds for `to` or owes its paired hub's carrier, of
    /// `from`'s, and what it ever sealed to that paired hub.
    async fn holds(&self, from: &Ident, to: &Ident) -> Vec<(Kind, Vec<u8>)> {
        let d = to.id().to_bytes();
        let mut items: Vec<Vec<u8>> = self
            .node
            .f
            .with_store(move |s| s.custody_fetch(&d, 0, 1_000))
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|i| i.bytes)
            .collect();
        if let Some(far) = &self.far {
            self.node.f.forward_take(far.id(), 64).await.unwrap();
            for put in read_as(
                &self.node.ident.sealed_to(&far.enc()),
                far,
                &self.node.ident,
            ) {
                if put.kind == Kind::CustodyPut {
                    items.push(decode_put(&put.payload).expect("a put").1.to_vec());
                }
            }
        }
        read_as(&items, to, from)
            .into_iter()
            .map(|i| (i.kind, i.payload))
            .collect()
    }
}

const RELAYED: &[u8] = b"a fix that may go by the hub";
const ASK: &[u8] = b"a repair request";
const FIX: &[u8] = b"a fix for one peer";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_no_attributed_link_a_direct_op_is_refused_and_nothing_is_queued() {
    let d = Dirs::new();
    let line = Line::new(&d, Some(false)).await;
    let (hub, m, p) = (line.hub.as_ref().unwrap(), &line.m, &line.p);
    let refused = || async {
        for (kind, direct_only) in [
            (Kind::AgentOp, true),
            (Kind::AgentOp, false), // an `AGENT_OP` is always direct
            (Kind::Patch, true),
        ] {
            let r =
                m.f.send_op(p.id(), kind, FIX.to_vec(), false, direct_only)
                    .await;
            assert!(matches!(r, Err(OpError::NotAttributed)), "{kind:?}: {r:?}");
        }
        settle(&m.f).await;
        m.f.retry_all().await.unwrap();
        settle(&m.f).await;
        assert_eq!(owed(&m.f, p.id()).await, (0, 0, Some(1)), "nothing kept");
        assert!(m.ident.sealed_to(&p.ident.enc()).is_empty(), "or sealed");
    };
    refused().await;
    // A dial that claims to be pia's and has not answered is not hers yet.
    m.t.maintain(line.wire.addr, Some(p.id()));
    until(10, || async {
        (p.t.connection_count() == 2).then_some(()) // the hub's and mia's
    })
    .await;
    tokio::time::sleep(QUIET).await;
    refused().await;
    line.wire.set_open(false);
    m.t.release(line.wire.addr);
    until(10, || async { (p.t.connection_count() == 1).then_some(()) }).await;
    settle(&m.f).await;
    assert!(hub.handed(&m.ident, &p.ident).is_empty());

    // The same payload without `direct_only` goes to the hub.
    m.f.send_op(p.id(), Kind::Patch, FIX.to_vec(), false, false)
        .await
        .expect("relayed");
    until(10, || async { (line.rec.calls().len() == 1).then_some(()) }).await;
    let sent = [(Kind::Patch, FIX.to_vec())];
    assert_eq!(hub.handed(&m.ident, &p.ident), sent);
    assert_eq!(hub.holds(&m.ident, &p.ident).await, sent);
    let (_, id, attributed, _) = line.rec.calls().remove(0);
    assert_eq!((id.sender, attributed), (m.id(), false), "by the mailbox");
}

/// `mia` queues two ops to `pia` on their own link, which dies before an ACK:
/// nothing she, her restarts or her hub do afterwards sends them anywhere
/// but on a link attributed to `pia`.
async fn waits_for_its_own_link(far: bool) {
    let d = Dirs::new();
    let mut line = Line::new(&d, Some(far)).await;
    line.meet().await;
    line.wire.set_dead(true);
    let pia = line.p.id();
    let ask = line
        .m
        .f
        .send_op(pia, Kind::AgentOp, ASK.to_vec(), true, false)
        .await
        .expect("attributed");
    let fix = line
        .m
        .f
        .send_op(pia, Kind::Patch, FIX.to_vec(), false, true)
        .await
        .expect("attributed");
    let expect = [
        (Kind::AgentOp, ask.seq(), true, ASK.to_vec()),
        (Kind::Patch, fix.seq(), false, FIX.to_vec()),
    ];
    let on_line = |v: Vec<Inner>| -> Vec<_> {
        v.into_iter()
            .map(|i| (i.kind, i.seq, i.receipt_strong, i.payload))
            .collect()
    };
    until(10, || async {
        (on_line(line.ops_on_line()) == expect).then_some(())
    })
    .await;
    line.wire.set_open(false);
    until(10, || async {
        (!attributed(&line.m.f, pia).await).then_some(())
    })
    .await;

    // What may be relayed is: the hub's connection works, and is read.
    line.m.f.send(pia, "by the hub", None).await.unwrap();
    line.m
        .f
        .send_op(pia, Kind::Patch, RELAYED.to_vec(), false, false)
        .await
        .expect("relayed");
    for round in 0..4 {
        let hub = line.hub.as_ref().unwrap();
        match round {
            0 => {
                for row in ops(&line.m.f, pia).await {
                    let _ = line.m.f.retry(row.id).await; // (some are delivered)
                }
                line.m.f.retry_all().await.unwrap();
            }
            1 => {
                hub.tap.cut();
                until(10, || async {
                    (!attributed(&line.m.f, hub.node.id()).await).then_some(())
                })
                .await;
            }
            _ => {
                line.m = line.again(round == 3).await;
                line.m.f.retry_all().await.unwrap();
            }
        }
        let hub = line.hub.as_ref().unwrap();
        until(10, || async {
            attributed(&line.m.f, hub.node.id()).await.then_some(())
        })
        .await;
        settle(&line.m.f).await;
        tokio::time::sleep(QUIET).await;
        let (mia, pia) = (&line.m.ident, &line.p.ident);
        for (place, found) in [
            ("written to the hub", hub.handed(mia, pia)),
            ("held by the hub", hub.holds(mia, pia).await),
        ] {
            let relayed = (Kind::Patch, RELAYED.to_vec());
            assert!(found.contains(&relayed), "round {round}, {place}");
            assert!(
                found.iter().any(|(k, _)| *k == Kind::Msg),
                "round {round}, {place}"
            );
            assert!(
                !found.iter().any(|(_, b)| b == ASK || b == FIX),
                "round {round}, {place}: {found:?}"
            );
        }
        let states: Vec<_> = ops(&line.m.f, line.p.id()).await[..2]
            .iter()
            .map(|r| r.state)
            .collect();
        assert_eq!(states, [MsgState::Sent; 2], "round {round}: still owed");
    }

    // Back on the line. While the dial only claims pia it carries no op (with
    // the `far` hub it carries her message at once, and she answers).
    let direct = |v: Vec<Inner>| -> Vec<_> {
        let mut v = on_line(v);
        v.retain(|(_, _, _, b)| b == ASK || b == FIX);
        v
    };
    assert_eq!(line.ops_on_line().len(), 2, "none since");
    line.wire.set_dead(false);
    line.wire.set_open(true);
    if !far {
        let here = line.p.t.connection_count();
        line.m.t.maintain(line.wire.addr, Some(pia));
        until(10, || async {
            (line.p.t.connection_count() == here + 1).then_some(())
        })
        .await;
        tokio::time::sleep(QUIET).await;
        line.m.f.retry_all().await.unwrap();
        settle(&line.m.f).await;
        assert!(!attributed(&line.m.f, pia).await);
        assert_eq!(direct(line.ops_on_line()).len(), 2, "none on a mere claim");
    }

    // Attributed: each arrives, once, as it was queued.
    line.meet().await;
    for row in &ops(&line.m.f, pia).await[..2] {
        until_state(&line.m.f, row.id, MsgState::Delivered, 10).await;
    }
    assert_eq!(direct(line.ops_on_line())[2..], expect);
    let mut calls = line.rec.calls();
    calls.retain(|c| c.3 != RELAYED);
    assert_eq!(
        calls,
        [
            (Kind::AgentOp, ask, true, ASK.to_vec()),
            (Kind::Patch, fix, true, FIX.to_vec()),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_direct_op_never_reaches_a_hub_or_its_mailbox() {
    waits_for_its_own_link(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_direct_op_never_reaches_a_pair_or_a_carrier() {
    waits_for_its_own_link(true).await;
}

/// A packet of `pia`'s that `mia` has not seen, as a hub holds one.
fn passed_on(line: &Line) -> Vec<u8> {
    let body = MessageBody::text("passed on").encode();
    // An epoch of its own: pia's fabric numbers hers.
    let seq = MsgSeq::new(u64::from(u32::MAX), 1);
    let inner = Inner::new(&line.p.id(), Kind::Msg, seq, body);
    let mia = keys(&line.m.ident);
    seal_envelope(&*line.p.ident, &mia, Priority::Interactive, &inner).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_that_passes_on_a_packet_of_the_peers_gets_no_op() {
    let d = Dirs::new();
    let line = Line::new(&d, None).await;
    line.meet().await;
    line.wire.set_dead(true);
    let (m, pia) = (&line.m, line.p.id());
    m.f.send_op(pia, Kind::AgentOp, ASK.to_vec(), false, true)
        .await
        .expect("attributed");
    line.wire.set_open(false);
    m.t.release(line.wire.addr);
    until(10, || async {
        (!attributed(&m.f, pia).await).then_some(())
    })
    .await;

    // A hub by hand, with no announce: hung up on, and pia's packet unread.
    let mut s = TcpStream::connect(m.addr).await.unwrap();
    s.write_all(&HELLO).await.unwrap();
    s.write_all(&encode_frame(T_SEALED, &passed_on(&line)).unwrap())
        .await
        .unwrap();
    read_hello(&mut s).await.unwrap();
    let hung_up = async { while read_frame(&mut s).await.is_ok() {} };
    tokio::time::timeout(T, hung_up).await.expect("hung up on");
    assert!(!attributed(&m.f, pia).await);

    // With its own announce, then a fresh packet of pia's.
    let hub = Ident::new("hub", ROLE_MAILBOX);
    let mut s = TcpStream::connect(m.addr).await.unwrap();
    s.write_all(&HELLO).await.unwrap();
    s.write_all(&encode_frame(T_ANNOUNCE, &hub.announce_bytes()).unwrap())
        .await
        .unwrap();
    let pkt = passed_on(&line);
    s.write_all(&encode_frame(T_SEALED, &pkt).unwrap())
        .await
        .unwrap();
    until(10, || async { attributed(&m.f, pia).await.then_some(()) }).await;

    let r =
        m.f.send_op(pia, Kind::Patch, FIX.to_vec(), false, true)
            .await;
    assert!(matches!(r, Err(OpError::NotAttributed)), "{r:?}");
    m.f.retry_all().await.unwrap();
    let mut got = Vec::new();
    read_hello(&mut s).await.unwrap();
    let mut wait = T; // for mia's answer to pia, then for what must not come
    while let Ok(Ok((ty, body))) = tokio::time::timeout(wait, read_frame(&mut s)).await {
        if ty == T_SEALED {
            got.extend(read_as([&body], &line.p.ident, &m.ident));
            wait = QUIET;
        }
    }
    assert!(got.iter().any(|i| i.kind == Kind::Ack), "mia answers pia");
    assert!(
        !got.iter()
            .any(|i| matches!(i.kind, Kind::AgentOp | Kind::Patch)),
        "{got:?}"
    );
}

/// As above, on a connection whose claim `mia` no longer has: she hung up on
/// it (it replayed her own announce), and the packet was already queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_with_no_claim_left_gets_no_op() {
    let d = Dirs::new();
    let line = Line::new(&d, None).await;
    line.meet().await;
    line.wire.set_dead(true);
    let (m, pia) = (&line.m, line.p.id());
    m.f.send_op(pia, Kind::AgentOp, ASK.to_vec(), false, true)
        .await
        .expect("attributed");
    line.wire.set_open(false);
    m.t.release(line.wire.addr);
    until(10, || async {
        (!attributed(&m.f, pia).await).then_some(())
    })
    .await;

    let (events, _far_events) = mpsc::unbounded_channel();
    let end = |id: &str, announce, events| EndSpec {
        id: LinkId::new(id),
        announce,
        events,
        cfg: LossyConfig::default(),
    };
    let hub = Ident::new("hub", ROLE_MAILBOX);
    let (near, far) = lossy::pair(
        end("lossy-m", m.ident.announce_bytes(), m.f.link_events()),
        end("lossy-hub", hub.announce_bytes(), events),
    );
    let mia = PeerAddr::Opaque(b"lossy-a".to_vec());
    for frame in [
        Frame::announce(m.ident.announce_bytes()),
        Frame::sealed(passed_on(&line)),
    ] {
        far.send(mia.clone(), frame).await.unwrap();
    }
    m.f.add_link(near, None).await.unwrap();
    until(10, || async { attributed(&m.f, pia).await.then_some(()) }).await;

    let r =
        m.f.send_op(pia, Kind::Patch, FIX.to_vec(), false, true)
            .await;
    assert!(matches!(r, Err(OpError::NotAttributed)), "{r:?}");
    m.f.retry_all().await.unwrap();
    settle(&m.f).await;
    let mut got = Vec::new();
    while let Ok((_, frame)) = tokio::time::timeout(QUIET, far.recv()).await {
        if frame.frame_type == FrameType::Sealed {
            got.extend(read_as([&frame.bytes], &line.p.ident, &m.ident));
        }
    }
    assert!(got.iter().any(|i| i.kind == Kind::Ack), "mia answers pia");
    assert!(
        !got.iter()
            .any(|i| matches!(i.kind, Kind::AgentOp | Kind::Patch)),
        "{got:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_ops_are_bounded_hold_no_message_back_and_are_no_chat() {
    let d = Dirs::new();
    let line = Line::new(&d, Some(false)).await;
    line.meet().await;
    let (f, pia) = (&line.m.f, line.p.id());
    until(10, || async {
        let t = f.threads().await.unwrap().remove(0);
        (t.states.queued + t.states.sent + t.states.relayed == 0).then_some(())
    })
    .await;
    let hellos = f.thread(pia, 1_000).await.unwrap().messages.len();
    // Every op is a hole before the message after it.
    line.wire.set_dead(true);
    let mut msgs = Vec::new();
    for i in 0..MAX_WAITING_OPS {
        let kind = [Kind::AgentOp, Kind::Patch][i % 2];
        f.send_op(pia, kind, vec![i as u8; 600], false, true)
            .await
            .expect("room");
        msgs.push(f.send(pia, &format!("message {i}"), None).await.unwrap());
    }
    let before = owed(f, pia).await;
    let r = f.send_op(pia, Kind::Patch, FIX.to_vec(), false, true).await;
    assert!(matches!(r, Err(OpError::TooManyWaiting)), "{r:?}");
    assert_eq!(owed(f, pia).await, before, "nothing kept");
    line.wire.set_open(false);
    // The messages go by the hub, past every hole.
    for id in msgs {
        until_state(f, id, MsgState::Delivered, 10).await;
    }
    assert!(line.rec.calls().is_empty());

    // Neither view of the chat shows an op.
    let t = f.thread(pia, 1_000).await.unwrap();
    assert_eq!(t.messages.len(), hellos + MAX_WAITING_OPS);
    assert!(t.messages.iter().all(|m| m.text.is_some()));
    let t = f.thread(pia, 3).await.unwrap();
    let texts: Vec<_> = t.messages.iter().map(|m| m.text.as_deref()).collect();
    assert_eq!(
        texts,
        [Some("message 5"), Some("message 6"), Some("message 7")]
    );
    assert!(t.more);
    let t = f.threads().await.unwrap().remove(0);
    assert_eq!(
        t.last.and_then(|m| m.text).as_deref(),
        Some("message 7"),
        "the newest message, not the newest row"
    );
    assert_eq!(
        (t.states.queued, t.states.sent, t.states.relayed),
        (0, 0, 0)
    );

    // On their own link every op arrives, and there is room again.
    line.wire.set_dead(false);
    line.wire.set_open(true);
    line.meet().await;
    for row in ops(f, pia).await {
        until_state(f, row.id, MsgState::Delivered, 10).await;
    }
    assert_eq!(line.rec.calls().len(), MAX_WAITING_OPS);
    let t = f.threads().await.unwrap().remove(0);
    let texts = f.thread(pia, 1_000).await.unwrap().messages.len();
    assert_eq!(t.states.delivered, texts as u64, "no delivered op");
    f.send_op(pia, Kind::Patch, FIX.to_vec(), false, true)
        .await
        .expect("room again");
    assert_eq!(f.attributed_on(pia).await.unwrap(), Some(LinkKind::TcpLan));
}

/// A request asked for again at every link event (Layer 9 §12.2), its
/// recipient taking none: one op waits, not one an event, and there is room
/// for another. ACKed, the same request is a new op.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_op_asked_for_again_while_it_waits_is_the_same_op() {
    let d = Dirs::new();
    let line = Line::new(&d, None).await;
    line.meet().await;
    line.wire.set_dead(true);
    let (f, pia) = (&line.m.f, line.p.id());
    let ask = |kind, body: &[u8], strong| f.send_op(pia, kind, body.to_vec(), strong, true);
    let first = ask(Kind::AgentOp, ASK, false).await.expect("room");
    let before = owed(f, pia).await;
    for _ in 0..=MAX_WAITING_OPS {
        assert_eq!(ask(Kind::AgentOp, ASK, false).await.unwrap(), first);
    }
    assert_eq!(owed(f, pia).await, before, "nothing queued again");
    // Another payload, kind or term is another op.
    let mut want = vec![(Kind::AgentOp, first, true, ASK.to_vec())];
    for (kind, body, strong) in [
        (Kind::AgentOp, FIX, false),
        (Kind::Patch, ASK, false),
        (Kind::AgentOp, ASK, true),
    ] {
        let id = ask(kind, body, strong).await.expect("room");
        assert!(want.iter().all(|w| w.1 != id), "{kind:?} {strong}");
        want.push((kind, id, true, body.to_vec()));
    }
    line.wire.set_open(false);
    until(10, || async { (!attributed(f, pia).await).then_some(()) }).await;
    line.wire.set_dead(false);
    line.wire.set_open(true);
    line.meet().await;
    for row in ops(f, pia).await {
        until_state(f, row.id, MsgState::Delivered, 10).await;
    }
    let mut calls = line.rec.calls();
    calls.sort_by_key(|c| c.1.seq().n);
    assert_eq!(calls, want, "each once");
    let again = ask(Kind::AgentOp, ASK, false).await.expect("room");
    assert_ne!(again, first);
}

/// A hub's thread with a member may hold nothing but ops of up to a frame
/// each. Here no op row can be loaded at all, and the chat is listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_is_listed_without_loading_its_ops() {
    let d = Dirs::new();
    let (ada, ben, cleo) = (
        Ident::new("ada", 0),
        Ident::new("ben", 0),
        Ident::new("cleo", 0),
    );
    let f = start(&ada, &d.node("ada"), FabricSettings::default());
    for who in [&ben, &cleo] {
        let card = card_text(&who.announce_bytes());
        f.add_contact_card(&card).await.unwrap();
    }
    f.send(ben.id(), "one", None).await.unwrap();
    f.send(ben.id(), "two", None).await.unwrap();
    for who in [&ben, &cleo] {
        let (own, peer) = (ada.id().to_bytes(), who.id().to_bytes());
        f.with_store(move |s| {
            for i in 0..100u8 {
                let kind = [Kind::AgentOp, Kind::Patch][usize::from(i % 2)].byte();
                s.queue_own_message(&NewMessage {
                    peer,
                    sender: own,
                    stream: 0,
                    kind,
                    class: Class::from_kind(kind),
                    body: &[i; 600],
                    blob_refs: Some(&[1, 1, 1]),
                    reason: None,
                    pinned: false,
                })
                .unwrap();
            }
        })
        .await
        .unwrap();
    }
    let sql = "UPDATE messages SET received_local_seq = -1 WHERE kind IN (16, 19)";
    let spoilt = raw_store(&ada, &d.node("ada")).execute(sql, []);
    assert_eq!(spoilt.unwrap(), 200);
    let p = ben.id().to_bytes();
    let row = f.with_store(move |s| s.messages_newest(&p, 1)).await;
    assert!(row.unwrap().is_err(), "an op row does not load");

    let texts = |m: &[mesh111::fabric::MessageView]| -> Vec<_> {
        m.iter()
            .map(|m| m.text.clone().unwrap_or_default())
            .collect()
    };
    let list = f.threads().await.expect("listed");
    assert_eq!(list.len(), 1, "no chat with cleo");
    let queued = StateCounts {
        queued: 2,
        ..StateCounts::default()
    };
    assert_eq!(list[0].states, queued, "the two texts, no op");
    assert_eq!(texts(list[0].last.as_slice()), ["two"]);
    let page = f.thread(ben.id(), 1).await.expect("a page");
    assert_eq!(
        (texts(&page.messages), page.more),
        (vec!["two".into()], true)
    );
    let page = f.thread(ben.id(), 500).await.expect("a page");
    assert_eq!(texts(&page.messages), ["one", "two"]);
    assert!(!page.more);
    let page = f.thread(cleo.id(), 500).await.expect("a contact");
    assert!(page.messages.is_empty() && !page.more);
}
