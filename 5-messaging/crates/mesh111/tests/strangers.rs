//! §7.2 (3), §18 rule 1 over the real L2 counter store (`id111`'s
//! `CounterStore`): whoever can reach a node can mint identities, so what a
//! stranger sends leaves no counter record, and the table's 1,024 places stay
//! for the peers the owner knows. 1,100 minted senders, over `tcp-lan` and as
//! mailbox items, and minted enrollments; a node filled before the fix;
//! and a peer whose record was dropped, back again with its old packets.

mod common;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use id111::counters::{CounterStore, Freshness as L2Freshness, MAX_COUNTER_PEERS};
use id111::keyset::NodeId;
use id111::seal::SealHeader;
use mesh111::contacts::card_text;
use mesh111::envelope::{
    blake2b_256, open_envelope, seal_envelope, Inner, Kind, PeerKeys, Priority,
};
use mesh111::fabric::{Fabric, FabricSettings, HomeHub, SettingsPatch};
use mesh111::ids::MsgSeq;
use mesh111::keys::StoreKey;
use mesh111::link::tcp_lan::{
    encode_frame, read_frame, read_hello, TcpLan, HELLO, T_ANNOUNCE, T_SEALED,
};
use mesh111::link::Dialer;
use mesh111::mailbox::{encode_enroll, encode_put, EnrollOk, EnrollStatus};
use mesh111::outbox::MessageBody;
use mesh111::sealer::{Direction, Freshness, Key32, Sealer, SealerError};
use mesh111::store::{MsgState, OpenParams, Store};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

/// More than the table holds.
const MINTED: usize = MAX_COUNTER_PEERS + 76;

/// An identity handle whose counters are the real store's, as the daemon's.
struct Keeper {
    ident: Arc<Ident>,
    counters: Mutex<CounterStore>,
    /// As the release before: no high-water to keep of a forgotten peer.
    before: AtomicBool,
}

impl Keeper {
    fn open(ident: &Arc<Ident>, dir: &Path) -> Arc<Keeper> {
        std::fs::create_dir_all(dir).unwrap();
        let counters = CounterStore::open(dir)
            .or_else(|_| CounterStore::create(dir))
            .expect("counter store");
        Arc::new(Keeper {
            ident: ident.clone(),
            counters: Mutex::new(counters),
            before: AtomicBool::new(false),
        })
    }

    fn records(&self) -> usize {
        self.counters.lock().unwrap().peer_count()
    }

    fn sent_to(&self, peer: &NodeId) -> Option<u64> {
        let c = self.counters.lock().unwrap();
        c.peer_traffic(peer).map(|t| t.send_last())
    }
}

fn err(e: id111::counters::CounterError) -> SealerError {
    SealerError::Counters(e.to_string())
}

fn verdict(f: L2Freshness) -> Freshness {
    match f {
        L2Freshness::Fresh => Freshness::Fresh,
        L2Freshness::Stale => Freshness::Stale,
    }
}

impl Sealer for Keeper {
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
        let mut c = self.counters.lock().unwrap();
        c.next_send_counter(peer).map_err(err)
    }
    fn observe_counter(&self, peer: &NodeId, counter: u64) -> Result<Freshness, SealerError> {
        let mut c = self.counters.lock().unwrap();
        c.observe_known(peer, counter).map(verdict).map_err(err)
    }
    fn observe_stranger(&self, peer: &NodeId, counter: u64) -> Result<Freshness, SealerError> {
        let mut c = self.counters.lock().unwrap();
        c.observe_stranger(peer, counter).map(verdict).map_err(err)
    }
    fn next_stranger_counter(&self, peer: &NodeId) -> Result<u64, SealerError> {
        let mut c = self.counters.lock().unwrap();
        c.next_stranger_counter(peer).map_err(err)
    }
    fn keep_counters(&self, keep: HashSet<NodeId>) {
        self.counters.lock().unwrap().keep_peers(keep);
    }
    fn received_high(&self, peer: &NodeId) -> Option<u64> {
        if self.before.load(Relaxed) {
            return None;
        }
        self.counters.lock().unwrap().received_high(peer)
    }
    fn next_announce_counter(&self) -> Result<u64, SealerError> {
        let mut c = self.counters.lock().unwrap();
        c.next_announce_counter().map_err(err)
    }
    fn announce_last(&self) -> u64 {
        self.counters.lock().unwrap().announce_last()
    }
    fn random(&self, out: &mut [u8]) -> Result<(), SealerError> {
        self.ident.random(out)
    }
    fn store_secret(&self) -> Result<Key32, SealerError> {
        self.ident.store_secret()
    }
}

/// A node over [`Keeper`], listening on `tcp-lan`.
struct Node {
    k: Arc<Keeper>,
    f: Fabric,
    t: TcpLan,
    addr: SocketAddr,
    dir: PathBuf,
}

impl Node {
    async fn start(ident: &Arc<Ident>, dir: PathBuf, settings: FabricSettings) -> Node {
        let k = Keeper::open(ident, &dir.join("identity"));
        let key = StoreKey::from_bytes(blake2b_256(&[b"f1-key", ident.id().as_bytes()]));
        let params = OpenParams {
            announce_last: k.announce_last(),
            restore_floor_set: false,
        };
        let (store, decision) = Store::open(&dir.join("fabric"), &key, &params).expect("store");
        let f = Fabric::start(k.clone(), store, decision, settings).expect("fabric");
        let t = tcp(&f, ident, "tcp");
        add_tcp(&f, &t, true).await;
        let addr = listen(&t, 0).await;
        Node { k, f, t, addr, dir }
    }

    async fn new(d: &Dirs, name: &str, settings: FabricSettings) -> Node {
        Node::start(&Ident::new(name, 0), d.node(name), settings).await
    }

    /// An orderly stop and a start, as the daemon's.
    async fn restart(self) -> Node {
        let settings = self.f.settings().await.unwrap();
        self.f.shutdown().await.unwrap();
        self.t.shutdown();
        self.k.counters.lock().unwrap().shutdown().unwrap();
        Node::start(&self.k.ident, self.dir, settings).await
    }

    fn id(&self) -> NodeId {
        self.k.ident.id()
    }

    fn keys(&self) -> PeerKeys {
        keys(&self.k.ident)
    }

    /// `to` takes a message of this node's, directly.
    async fn reaches(&self, to: &Node, text: &str) {
        self.t.maintain(to.addr, Some(to.id()));
        let id = self.f.send(to.id(), text, None).await.unwrap();
        until_state(&self.f, id, MsgState::Delivered, 10).await;
        self.t.release(to.addr);
    }

    async fn stop(self) {
        self.f.abort();
        self.t.shutdown();
    }
}

fn keys(i: &Ident) -> PeerKeys {
    PeerKeys {
        node_id: i.id(),
        enc_pubkey: i.enc(),
    }
}

/// One packet with the sender's card in it (INTRO).
fn intro(from: &Ident, to: &PeerKeys, kind: Kind, seq: MsgSeq, body: Vec<u8>) -> Vec<u8> {
    let mut inner = Inner::new(&from.id(), kind, seq, body);
    inner.card = Some(from.announce_bytes());
    seal_envelope(from, to, Priority::Interactive, &inner).expect("sealed")
}

fn first_message(from: &Ident, to: &PeerKeys) -> Vec<u8> {
    let body = MessageBody::text("hi").encode();
    intro(from, to, Kind::Msg, MsgSeq::new(1, 1), body)
}

/// `make` for each of `n` identities nobody has seen before.
fn mint(n: usize, tag: &str, make: impl Fn(&Ident) -> Vec<u8> + Sync) -> Vec<Vec<u8>> {
    let one = |i: usize| make(&Ident::new(&format!("minted-{tag}-{i}"), 0));
    std::thread::scope(|s| {
        let parts: Vec<_> = (0..4)
            .map(|p| s.spawn(move || (p..n).step_by(4).map(one).collect::<Vec<_>>()))
            .collect();
        parts.into_iter().flat_map(|h| h.join().unwrap()).collect()
    })
}

/// A raw connection: hello, `who`'s announce, and the node's read back.
async fn raw(to: SocketAddr, who: &Ident) -> TcpStream {
    let mut s = TcpStream::connect(to).await.unwrap();
    s.write_all(&HELLO).await.unwrap();
    let ann = encode_frame(T_ANNOUNCE, &who.announce_bytes()).unwrap();
    s.write_all(&ann).await.unwrap();
    read_hello(&mut s).await.unwrap();
    assert_eq!(read_frame(&mut s).await.unwrap().0, T_ANNOUNCE);
    s
}

async fn write(s: &mut TcpStream, packets: &[Vec<u8>]) {
    let frames = packets
        .iter()
        .flat_map(|p| encode_frame(T_SEALED, p).unwrap())
        .collect::<Vec<u8>>();
    s.write_all(&frames).await.unwrap();
}

/// The next sealed frame (a keepalive may come before it).
async fn sealed(s: &mut TcpStream) -> Vec<u8> {
    loop {
        if let (T_SEALED, packet) = read_frame(s).await.unwrap() {
            return packet;
        }
    }
}

async fn refused(n: &Node, want: u64) {
    until(120, || async {
        let c = n.f.status().await.ok()?.counters;
        (c.refused_requests == want).then_some(())
    })
    .await;
}

/// What the finding took away: a node nobody has seen before enrolls here,
/// and a contact the owner has just added gets a message. `tag` names both.
async fn serves(d: &Dirs, n: &Node, tag: &str) {
    let member = Node::new(d, &format!("member-{tag}"), FabricSettings::default()).await;
    let offer = n.f.offer(Some(n.addr)).await.unwrap();
    let enroll = member.f.enroll(n.addr, &offer.code, Some(&offer.card));
    tokio::time::timeout(Duration::from_secs(10), enroll)
        .await
        .expect("the hub answers a new member")
        .expect("enrolled");
    let contact = Node::new(d, &format!("contact-{tag}"), FabricSettings::default()).await;
    exchange_cards(&n.f, &contact.f).await;
    n.reaches(&contact, "hello").await;
    assert_eq!(n.f.status().await.unwrap().counters.errors, 0, "{tag}");
    contact.stop().await;
    member.stop().await;
}

/// 1,100 minted senders on one `tcp-lan` connection: the pending requests are
/// all that is left of them, and the node serves new peers, also after a
/// restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn minted_senders_over_tcp_lan_leave_the_counter_table_to_real_peers() {
    let d = Dirs::new();
    let n = Node::new(&d, "node", hub_settings()).await;
    let to = n.keys();
    let packets = mint(MINTED, "lan", |m| first_message(m, &to));
    let mut s = raw(n.addr, &Ident::new("mallory", 0)).await;
    write(&mut s, &packets).await;
    refused(&n, MINTED as u64 - 256).await;
    assert_eq!(n.k.records(), 256, "a record per pending request");
    serves(&d, &n, "before").await;
    let n = n.restart().await;
    serves(&d, &n, "after").await;
}

/// The same senders as mailbox items: one enrolled member puts them into
/// another's mailbox, with no way to reach it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn minted_senders_as_mailbox_items_leave_the_counter_table_to_real_peers() {
    let d = Dirs::new();
    let hub = Node::new(&d, "hub", hub_settings()).await;
    let n = Node::new(&d, "node", hub_settings()).await;
    let mallory = Ident::new("mallory", 0);
    for card in [n.k.ident.announce_bytes(), mallory.announce_bytes()] {
        // both enrolled here before
        hub.f.add_contact_card(&card_text(&card)).await.unwrap();
    }
    let ids = [n.id(), mallory.id()];
    hub.f
        .with_store(move |s| {
            for id in ids {
                let mut row = s.contact(id.as_bytes()).unwrap().unwrap();
                row.trust = mesh111::store::Trust::Enrolled;
                s.contact_upsert(&row).unwrap();
            }
        })
        .await
        .unwrap();
    n.f.patch_settings(SettingsPatch {
        request_quota: Some(Some(8)),
        ..SettingsPatch::default()
    })
    .await
    .unwrap();
    let (to, via) = (n.keys(), hub.keys());
    let items = mint(MINTED, "item", |m| first_message(m, &to));
    let puts: Vec<Vec<u8>> = items
        .iter()
        .map(|item| {
            let put = encode_put(&to.node_id, item);
            let inner = Inner::new(&mallory.id(), Kind::CustodyPut, MsgSeq::CONTROL, put);
            seal_envelope(&*mallory, &via, Priority::Interactive, &inner).unwrap()
        })
        .collect();
    let mut s = raw(hub.addr, &mallory).await;
    write(&mut s, &puts).await;
    // The hub is the node's home hub: it fetches what is held for it.
    let dir = n.dir.clone();
    n.f.add_contact_card(&card_text(&hub.k.ident.announce_bytes()))
        .await
        .unwrap();
    n.f.shutdown().await.unwrap();
    n.t.shutdown();
    n.k.counters.lock().unwrap().shutdown().unwrap();
    let settings = FabricSettings {
        home_hub: Some(HomeHub {
            node_id: hub.id(),
            address: None,
        }),
        ..hub_settings()
    };
    let n = Node::start(&n.k.ident, dir, settings).await;
    n.t.maintain(hub.addr, Some(hub.id()));
    refused(&n, MINTED as u64 - 8).await;
    assert_eq!(n.k.records(), 9, "the hub, and a record per request");
    serves(&d, &n, "before").await;
    let n = n.restart().await;
    serves(&d, &n, "after").await;
}

/// A refused `ENROLL` is answered (§7.3), so a node may be made to send to
/// strangers too. The answers share one sequence: no record, and no two
/// packets to one node with the same counter, its `ENROLL_OK` included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_enrollments_leave_no_record_and_repeat_no_counter() {
    let d = Dirs::new();
    let n = Node::new(&d, "node", hub_settings()).await;
    let to = n.keys();
    let enroll = |m: &Ident, code: &[u8; 8]| {
        let body = encode_enroll(code);
        intro(m, &to, Kind::Enroll, MsgSeq::CONTROL, body)
    };
    let packets = mint(300, "enroll", |m| enroll(m, b"00000000"));
    let mut s = raw(n.addr, &Ident::new("mallory", 0)).await;
    write(&mut s, &packets).await;
    for _ in 0..packets.len() {
        sealed(&mut s).await;
    }
    assert_eq!(n.k.records(), 0);

    let late = Ident::new("late", 0);
    let mut last = 0;
    let mut answer = async |s: &mut TcpStream, code: &[u8; 8]| {
        write(s, &[enroll(&late, code)]).await;
        let packet = sealed(s).await;
        let got = open_envelope(&*late, &packet, &|_| vec![n.keys()]).unwrap();
        assert!(got.counter() > last, "{} after {last}", got.counter());
        last = got.counter();
        EnrollOk::decode(&got.inner.payload).unwrap().status
    };
    for _ in 0..3 {
        assert_eq!(answer(&mut s, b"00000000").await, EnrollStatus::Refused);
    }
    assert_eq!(n.k.records(), 0);
    let offer = n.f.offer(None).await.unwrap();
    let code = offer.code.replace('-', "");
    let code: &[u8; 8] = code.as_bytes().try_into().unwrap();
    assert_eq!(answer(&mut s, code).await, EnrollStatus::Ok);
    assert_eq!(n.k.records(), 1, "a member has one");
    serves(&d, &n, "before").await;
    let n = n.restart().await;
    serves(&d, &n, "after").await;
}

/// The counter table as 1,024 minted senders left it before the fix;
/// `answered`: by refused enrollments, each of which this node sent to.
fn fill(c: &mut CounterStore, answered: bool) {
    for i in 0.. {
        let id = NodeId::from(blake2b_256(&[b"minted", &u32::to_le_bytes(i)]));
        if c.observe_counter(&id, 1).is_err() || c.peer_count() == MAX_COUNTER_PEERS {
            break;
        }
        if answered {
            c.next_send_counter(&id).unwrap();
        }
    }
    assert_eq!(c.peer_count(), MAX_COUNTER_PEERS);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_filled_before_serves_new_peers_at_its_next_start() {
    for (cut, answered) in [(false, false), (true, false), (false, true), (true, true)] {
        let d = Dirs::new();
        let n = Node::new(&d, "node", hub_settings()).await;
        // A contact from before, to whom nothing was ever sent.
        let old = Node::new(&d, "old", FabricSettings::default()).await;
        exchange_cards(&n.f, &old.f).await;
        n.f.shutdown().await.unwrap();
        n.t.shutdown();
        n.k.counters.lock().unwrap().shutdown().unwrap();
        // The release before knows no peers to keep.
        let mut c = CounterStore::open(&n.dir.join("identity")).unwrap();
        fill(&mut c, answered);
        assert!(c.next_send_counter(&old.id()).is_err());
        if !cut {
            c.shutdown().unwrap();
        }
        drop(c);
        let n = Node::start(&n.k.ident, n.dir, hub_settings()).await;
        n.reaches(&old, "still here").await;
        serves(&d, &n, "before").await;
        let n = n.restart().await;
        serves(&d, &n, "after").await;
    }
}

/// `packets` of `from`'s, again, on a connection of its own that claims to be
/// `from`: judged, and the connection attributed to nobody.
async fn replayed(from: &Ident, packets: &[Vec<u8>], to: &Node) {
    assert!(!packets.is_empty());
    // (without a card in it, a packet of no contact's opens for nobody)
    let judged = async || {
        let c = to.f.status().await.unwrap().counters;
        c.stale + c.dropped
    };
    let want = judged().await + packets.len() as u64;
    let mut s = raw(to.addr, from).await;
    write(&mut s, packets).await;
    until(10, || async { (judged().await == want).then_some(()) }).await;
    let st = to.f.status().await.unwrap();
    assert_eq!(st.links[0].peers, 0, "a replay is never fresh");
}

/// A peer this node forgot, whose record then had to go, and who comes back:
/// what it sent before is never fresh again, before or after its return, and
/// what this node sends it goes on above what it sent before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forgotten_peer_that_comes_back_replays_nothing() {
    let d = Dirs::new();
    let n = Node::new(&d, "node", hub_settings()).await;
    // Pat was a contact; Sam's request was dismissed, nothing ever sent.
    let pat = Node::new(&d, "pat", FabricSettings::default()).await;
    let sam = Node::new(&d, "sam", FabricSettings::default()).await;
    exchange_cards(&n.f, &pat.f).await;
    let card = card_text(&n.k.ident.announce_bytes());
    sam.f.add_contact_card(&card).await.unwrap();
    sam.t.maintain(n.addr, Some(n.id()));
    for text in ["one", "two", "three"] {
        pat.reaches(&n, text).await;
        sam.f.send(n.id(), text, None).await.unwrap();
    }
    until(10, || async {
        (inbox(&n.f, sam.id()).await.len() == 3).then_some(())
    })
    .await;
    // Kim was a contact too, and only ever sent a control packet.
    let kim = Ident::new("kim", 0);
    let kims = card_text(&kim.announce_bytes());
    n.f.add_contact_card(&kims).await.unwrap();
    let ack = Inner::new(&kim.id(), Kind::Ack, MsgSeq::CONTROL, vec![0]);
    let kim_sent = [seal_envelope(&*kim, &n.keys(), Priority::Control, &ack).unwrap()];
    let mut s = raw(n.addr, &kim).await;
    write(&mut s, &kim_sent).await;
    until(10, || async {
        n.k.received_high(&kim.id()).is_some().then_some(())
    })
    .await;
    drop(s);

    let sent = n.k.sent_to(&pat.id()).unwrap();
    assert!(sent >= 3 && n.k.sent_to(&sam.id()) == Some(0) && n.k.sent_to(&kim.id()) == Some(0));
    sam.t.release(n.addr);
    n.k.before.store(true, Relaxed);
    n.f.forget_contact(sam.id()).await.unwrap();
    n.k.before.store(false, Relaxed);
    for id in [pat.id(), kim.id()] {
        n.f.forget_contact(id).await.unwrap();
    }
    until(10, || async {
        let s = n.f.status().await.ok()?;
        (s.links[0].peers == 0).then_some(())
    })
    .await;
    fill(&mut n.k.counters.lock().unwrap(), false);
    let n = n.restart().await;
    assert_eq!(n.k.records(), 0, "nobody is known here");

    // Before the owner brings them back (Sam's packets file its request
    // again), and after.
    let old = |i: &Ident| i.sealed_to(&n.k.ident.enc());
    let (pat_sent, sam_sent) = (old(&pat.k.ident), old(&sam.k.ident));
    replayed(&sam.k.ident, &sam_sent, &n).await;
    replayed(&pat.k.ident, &pat_sent, &n).await;
    n.f.contact(sam.id()).await.expect("a request again");
    for (who, packets) in [(&pat, &pat_sent), (&sam, &sam_sent)] {
        let card = card_text(&who.k.ident.announce_bytes());
        n.f.add_contact_card(&card).await.unwrap();
        replayed(&who.k.ident, packets, &n).await;
        assert_eq!(inbox(&n.f, who.id()).await.len(), 3, "and nothing twice");
    }
    n.f.add_contact_card(&kims).await.unwrap();
    replayed(&kim, &kim_sent, &n).await;
    // They themselves are heard at once, and answered.
    for who in [&pat, &sam] {
        who.reaches(&n, "back").await;
        assert_eq!(inbox(&n.f, who.id()).await.len(), 4);
    }
    assert!(n.k.sent_to(&pat.id()).unwrap() > sent);
}

/// A stranger of whom nothing was kept has no record that says "seen", so a
/// copy of its packet is as good as the packet. It gains whoever sends it
/// nothing: no connection is taken for the stranger's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_of_a_refused_strangers_packet_takes_no_connection() {
    let d = Dirs::new();
    let n = Node::new(&d, "node", hub_settings()).await;
    n.f.patch_settings(SettingsPatch {
        request_quota: Some(Some(0)),
        ..SettingsPatch::default()
    })
    .await
    .unwrap();
    let (to, vic) = (n.keys(), Ident::new("vic", 0));
    let packets = [
        first_message(&vic, &to),
        intro(
            &vic,
            &to,
            Kind::Enroll,
            MsgSeq::CONTROL,
            encode_enroll(b"00000000"),
        ),
    ];
    for copies in 1..=3 {
        let mut s = raw(n.addr, &Ident::new("mallory", 0)).await;
        write(&mut s, &packets).await;
        sealed(&mut s).await; // the refusal
        let st = n.f.status().await.unwrap();
        assert_eq!(st.counters.refused_requests, copies);
        assert_eq!(st.links[0].peers, 0, "attributed to nobody");
    }
    // The owner makes room, and the same stranger's request is filed: now the
    // connection it came on is its own, and a copy of that packet, or of one
    // that was refused before it, takes none.
    n.f.patch_settings(SettingsPatch {
        request_quota: Some(Some(1)),
        ..SettingsPatch::default()
    })
    .await
    .unwrap();
    let mut s = raw(n.addr, &vic).await;
    let first = [first_message(&vic, &to)];
    write(&mut s, &first).await;
    attributed(&n, 1).await;
    drop(s);
    attributed(&n, 0).await;
    replayed(&vic, &first, &n).await;
    replayed(&vic, &packets, &n).await;
    n.stop().await;
}

/// `want` connections of `n`'s are attributed to somebody.
async fn attributed(n: &Node, want: usize) {
    until(10, || async {
        (n.f.status().await.ok()?.links[0].peers == want).then_some(())
    })
    .await;
}

/// The usual case, a table with room: the record of a dismissed request is
/// still there when its sender writes again. The new request's connection is
/// its own, so the owner's answer needs no other way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dismissed_requester_who_writes_again_is_answered_on_its_connection() {
    let d = Dirs::new();
    let n = Node::new(&d, "node", hub_settings()).await;
    let (to, sam) = (n.keys(), Ident::new("sam", 0));
    for _ in 0..2 {
        let mut s = raw(n.addr, &sam).await;
        write(&mut s, &[first_message(&sam, &to)]).await;
        attributed(&n, 1).await;
        n.f.forget_contact(sam.id()).await.unwrap();
        drop(s);
        attributed(&n, 0).await;
        assert_eq!(n.k.records(), 1, "nothing asked for its place");
    }
    let mut s = raw(n.addr, &sam).await;
    write(&mut s, &[first_message(&sam, &to)]).await;
    attributed(&n, 1).await;
    let card = card_text(&sam.announce_bytes());
    n.f.add_contact_card(&card).await.unwrap();
    n.f.send(sam.id(), "hello back", None).await.unwrap();
    let packet = tokio::time::timeout(Duration::from_secs(10), sealed(&mut s))
        .await
        .expect("answered here");
    open_envelope(&*sam, &packet, &|_| vec![n.keys()]).unwrap();
    n.stop().await;
}
