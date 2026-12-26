//! §6.1 through §9: a delivery receipt reaches the sender whatever dies at
//! the wrong moment, in process (two members and a hub). The receiver has
//! stored the message; what it answered is lost with its connection, or it is
//! killed before the hub answered; the sender still reads `delivered`, the
//! message stands once in the thread and nothing is asked again afterwards.
//! A receipt lost on a direct connection is the sender's to ask for again,
//! unless the hub holds the sender's copy: then it goes through the hub too.

mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use mesh111::contacts::{card_text, ROLE_ALWAYS_ON_HUB, ROLE_MAILBOX};
use mesh111::fabric::{ContactPatch, Fabric, FabricSettings, HomeHub};
use mesh111::link::lossy::{DropFilter, LossyConfig, LossyEnd};
use mesh111::link::tcp_lan::TcpLan;
use mesh111::link::{Dialer, Frame, FrameType, Link, LinkEvent, LinkKind, PathProfile};
use mesh111::store::MsgState;

struct Node {
    ident: Arc<Ident>,
    f: Fabric,
    t: TcpLan,
    dir: PathBuf,
}

struct Mesh {
    d: Dirs,
    h: Node,
    at: SocketAddr,
}

impl Mesh {
    async fn new() -> Mesh {
        Mesh::named("hub").await
    }

    async fn named(hub: &str) -> Mesh {
        let d = Dirs::new();
        let ident = Ident::new(hub, ROLE_MAILBOX | ROLE_ALWAYS_ON_HUB);
        let dir = d.node("hub");
        let f = start(&ident, &dir, hub_settings());
        let t = tcp(&f, &ident, "tcp");
        add_tcp(&f, &t, true).await;
        let at = listen(&t, 0).await;
        let h = Node { ident, f, t, dir };
        Mesh { d, h, at }
    }

    async fn member(&self, name: &str) -> Node {
        let (ident, dir) = (Ident::new(name, 0), self.d.node(name));
        let f = start(&ident, &dir, FabricSettings::default());
        let t = tcp(&f, &ident, "tcp");
        add_tcp(&f, &t, true).await;
        let offer = self.h.f.offer(Some(self.at)).await.unwrap();
        f.enroll(self.at, &offer.code, Some(offer.card.as_str()))
            .await
            .unwrap();
        Node { ident, f, t, dir }
    }

    async fn peers(&self, n: usize) {
        until(10, || async {
            let s = self.h.f.status().await.ok()?;
            (s.links.iter().map(|l| l.peers).sum::<usize>() == n).then_some(())
        })
        .await;
    }

    /// `n` leaves its hub.
    async fn leaves(&self, n: &Node, others: usize) {
        n.t.release(self.at);
        self.peers(others).await;
    }

    fn returns(&self, n: &Node) {
        n.t.maintain(self.at, Some(self.h.ident.id()));
    }

    /// A connection `n` – hub on which only the first `alive` sealed frames
    /// of `n` arrive: the rest is lost with it.
    async fn dying(&self, n: &Node, alive: usize) -> (Arc<LossyEnd>, Arc<LossyEnd>) {
        let seen = Arc::new(AtomicUsize::new(0));
        let lost: DropFilter = Arc::new(move |f: &Frame| {
            f.frame_type == FrameType::Sealed && seen.fetch_add(1, Ordering::SeqCst) >= alive
        });
        lossy_pair(
            (&n.f, &n.ident),
            (&self.h.f, &self.h.ident),
            tcp_like(Some(lost)),
            tcp_like(None),
        )
        .await
    }
}

fn tcp_like(filter: Option<DropFilter>) -> LossyConfig {
    LossyConfig {
        profile: PathProfile::tcp_lan(),
        kind: LinkKind::TcpLan,
        filter,
        ..LossyConfig::default()
    }
}

/// A connection on which only the first `alive` sealed frames of the hub
/// arrive.
async fn short(m: &Mesh, n: &Node, alive: usize) -> (Arc<LossyEnd>, Arc<LossyEnd>) {
    let seen = Arc::new(AtomicUsize::new(0));
    let lost: DropFilter = Arc::new(move |f: &Frame| {
        f.frame_type == FrameType::Sealed && seen.fetch_add(1, Ordering::SeqCst) >= alive
    });
    lossy_pair(
        (&n.f, &n.ident),
        (&m.h.f, &m.h.ident),
        tcp_like(None),
        tcp_like(Some(lost)),
    )
    .await
}

/// Both ends see the connection go.
fn cut(a: (&Fabric, &LossyEnd), b: (&Fabric, &LossyEnd)) {
    for (f, end) in [a, b] {
        let _ = f.link_events().send(LinkEvent::Disconnected {
            link: end.id(),
            peer: end.peers().remove(0),
        });
    }
}

fn deaf() -> LossyConfig {
    tcp_like(Some(Arc::new(|f: &Frame| {
        f.frame_type == FrameType::Sealed
    })))
}

/// Bob holds `text` from Alice exactly once, and no node asks another for
/// anything any more (nothing here runs on a timer: a second stands for the
/// minute).
async fn once_and_quiet(m: &Mesh, a: &Node, b: (&Fabric, &Ident), text: &str) {
    let got = inbox(b.0, a.ident.id()).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].text.as_deref(), Some(text));
    let sealed = || {
        let (h, a, b): (&Ident, &Ident, &Ident) = (&m.h.ident, &a.ident, b.1);
        [(b, h), (h, b), (a, h), (h, a), (a, b), (b, a)].map(|(x, y)| x.sealed_to(&y.enc()).len())
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = sealed();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(sealed(), before, "asked again while idle");
}

/// Alice's message reaches Bob on a connection that is gone before his
/// receipt's put is answered. `restart`: he is killed there instead and comes
/// back from his store.
async fn lost_after_the_store_commit(restart: bool) {
    let m = Mesh::new().await;
    let (a, b) = (m.member("alice").await, m.member("bob").await);
    exchange_cards(&a.f, &b.f).await;
    m.leaves(&b, 1).await;
    let id = a.f.send(b.ident.id(), "stored", None).await.unwrap();
    until_state(&a.f, id, MsgState::Relayed, 10).await;

    // His fetch arrives; his receipt does not.
    let (eb, eh) = m.dying(&b, 1).await;
    until(10, || async {
        (inbox(&b.f, a.ident.id()).await.len() == 1).then_some(())
    })
    .await;
    until(10, || async { (eb.stats().dropped >= 1).then_some(()) }).await;
    if restart {
        b.f.abort();
        b.t.shutdown();
    }
    cut((&b.f, &eb), (&m.h.f, &eh));
    m.peers(1).await;
    assert_eq!(a.f.message(id).await.unwrap().state, MsgState::Relayed);

    if restart {
        let settings = FabricSettings {
            home_hub: Some(HomeHub {
                node_id: m.h.ident.id(),
                address: None,
            }),
            ..FabricSettings::default()
        };
        let f = start(&b.ident, &b.dir, settings);
        let t = tcp(&f, &b.ident, "tcp");
        add_tcp(&f, &t, true).await;
        t.maintain(m.at, Some(m.h.ident.id()));
        until_state(&a.f, id, MsgState::Delivered, 10).await;
        once_and_quiet(&m, &a, (&f, &b.ident), "stored").await;
    } else {
        m.returns(&b);
        until_state(&a.f, id, MsgState::Delivered, 10).await;
        once_and_quiet(&m, &a, (&b.f, &b.ident), "stored").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_lost_with_its_connection_goes_again_on_the_next() {
    lost_after_the_store_commit(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receiver_killed_before_its_receipt_is_answered_sends_it_after_the_restart() {
    lost_after_the_store_commit(true).await;
}

/// The person accepts a request while the hub is away: the receipt waits for
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_accepted_while_the_hub_is_away_is_answered_when_it_is_back() {
    let m = Mesh::new().await;
    let (a, b) = (m.member("alice").await, m.member("bob").await);
    a.f.add_contact_card(&card_text(&b.ident.announce_bytes()))
        .await
        .unwrap();
    let id = a.f.send(b.ident.id(), "hi, I am new", None).await.unwrap();
    until(10, || async {
        let c = b.f.contact(a.ident.id()).await.ok()?;
        c.request.then_some(())
    })
    .await;
    m.leaves(&b, 1).await;
    let accept = ContactPatch {
        accept: true,
        ..ContactPatch::default()
    };
    b.f.patch_contact(a.ident.id(), accept).await.unwrap();
    m.returns(&b);
    until_state(&a.f, id, MsgState::Delivered, 10).await;
    once_and_quiet(&m, &a, (&b.f, &b.ident), "hi, I am new").await;
}

/// The sender is connected directly when Bob fetches its message, so the
/// receipt goes there, and that connection dies with it. The hub holds the
/// sender's copy, so the sender would not send it again: the receipt goes
/// through the hub too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mailbox_items_receipt_lost_on_a_direct_connection_comes_through_the_hub() {
    let m = Mesh::new().await;
    let (a, b) = (m.member("alice").await, m.member("bob").await);
    exchange_cards(&a.f, &b.f).await;
    m.leaves(&b, 1).await;
    let id = a.f.send(b.ident.id(), "by the hub", None).await.unwrap();
    until_state(&a.f, id, MsgState::Relayed, 10).await;
    let (ea, eb) = lossy_pair((&a.f, &a.ident), (&b.f, &b.ident), deaf(), deaf()).await;
    until(10, || async { (ea.stats().dropped >= 1).then_some(()) }).await;

    m.returns(&b);
    until(10, || async { (eb.stats().dropped >= 1).then_some(()) }).await;
    cut((&a.f, &ea), (&b.f, &eb));
    until_state(&a.f, id, MsgState::Delivered, 10).await;
    once_and_quiet(&m, &a, (&b.f, &b.ident), "by the hub").await;
}

/// §6.1 on a direct connection, no hub in between: the sender's own link-down
/// marks its message lost, it sends again on the next connection and the
/// duplicate is acknowledged again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_lost_on_a_direct_connection_is_asked_for_by_the_sender() {
    let d = Dirs::new();
    let (ai, bi) = (Ident::new("alice", 0), Ident::new("bob", 0));
    let a = start(&ai, &d.node("alice"), FabricSettings::default());
    let b = start(&bi, &d.node("bob"), FabricSettings::default());
    exchange_cards(&a, &b).await;
    let (ea, eb) = lossy_pair((&a, &ai), (&b, &bi), tcp_like(None), deaf()).await;
    let id = a.send(bi.id(), "straight", None).await.unwrap();
    until(10, || async {
        (inbox(&b, ai.id()).await.len() == 1).then_some(())
    })
    .await;
    until(10, || async { (eb.stats().dropped >= 1).then_some(()) }).await;
    assert_eq!(a.message(id).await.unwrap().state, MsgState::Sent);
    cut((&a, &ea), (&b, &eb));

    let (bt, at) = (tcp(&b, &bi, "tcp"), tcp(&a, &ai, "tcp"));
    add_tcp(&b, &bt, false).await;
    add_tcp(&a, &at, false).await;
    let addr = listen(&bt, 0).await;
    at.maintain(addr, Some(bi.id()));
    until_state(&a, id, MsgState::Delivered, 10).await;
    assert_eq!(inbox(&b, ai.id()).await.len(), 1);
}

/// A backlog comes down over links that each die early, before the hub has
/// answered one receipt: every link brings the next ten items, none again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backlog_comes_down_over_links_that_die_early() {
    let m = Mesh::new().await;
    let (a, b) = (m.member("alice").await, m.member("bob").await);
    exchange_cards(&a.f, &b.f).await;
    m.leaves(&b, 1).await;
    let mut last = 0;
    for i in 0..40 {
        last =
            a.f.send(b.ident.id(), &format!("m{i}"), None)
                .await
                .unwrap();
    }
    until_state(&a.f, last, MsgState::Relayed, 20).await;
    let before = b.f.status().await.unwrap().counters.items_received;
    for link in 1..=4 {
        let (eb, eh) = short(&m, &b, 10).await;
        until(10, || async {
            (inbox(&b.f, a.ident.id()).await.len() == 10 * link).then_some(())
        })
        .await;
        // What is still on the way arrives: a cut end takes nothing more.
        tokio::time::sleep(Duration::from_millis(200)).await;
        cut((&b.f, &eb), (&m.h.f, &eh));
        m.peers(1).await;
    }
    let taken = b.f.status().await.unwrap().counters.items_received - before;
    assert_eq!(taken, 40, "nothing came twice");
    m.returns(&b);
    until_state(&a.f, last, MsgState::Delivered, 10).await;
}

/// Bob forgets Alice while his receipt for her message is still owed: the
/// next fetch does not bring that message, and her with it as a new request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forgotten_contact_does_not_come_back_with_an_unanswered_item() {
    let m = Mesh::new().await;
    let (a, b) = (m.member("alice").await, m.member("bob").await);
    exchange_cards(&a.f, &b.f).await;
    m.leaves(&b, 1).await;
    let id = a.f.send(b.ident.id(), "stored", None).await.unwrap();
    until_state(&a.f, id, MsgState::Relayed, 10).await;
    let (eb, eh) = m.dying(&b, 1).await;
    until(10, || async {
        (inbox(&b.f, a.ident.id()).await.len() == 1).then_some(())
    })
    .await;
    until(10, || async { (eb.stats().dropped >= 1).then_some(()) }).await;
    cut((&b.f, &eb), (&m.h.f, &eh));
    m.peers(1).await;
    assert_eq!(b.f.status().await.unwrap().hub.cursor, 0);
    b.f.forget_contact(a.ident.id()).await.unwrap();
    assert_eq!(b.f.status().await.unwrap().hub.cursor, 1, "waits no more");
    m.returns(&b);
    until(10, || async {
        b.f.status().await.ok()?.hub.reachable.then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(b.f.contact(a.ident.id()).await.is_err());
}

/// Bob moves to a second hub while a receipt of his has no answer at the
/// first: what counted there says nothing at the second, and forgetting the
/// sender does not carry it over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_waited_at_one_hub_does_not_count_at_the_next() {
    let (m, second) = (Mesh::new().await, Mesh::named("hub 2").await);
    let (a, b) = (m.member("alice").await, m.member("bob").await);
    let c = second.member("carol").await;
    exchange_cards(&a.f, &b.f).await;
    exchange_cards(&c.f, &b.f).await;
    m.leaves(&b, 1).await;
    let mut last = 0;
    for i in 0..5 {
        last =
            a.f.send(b.ident.id(), &format!("m{i}"), None)
                .await
                .unwrap();
    }
    until_state(&a.f, last, MsgState::Relayed, 10).await;
    let _ends = m.dying(&b, 1).await;
    until(10, || async {
        (inbox(&b.f, a.ident.id()).await.len() == 5).then_some(())
    })
    .await;

    let offer = second.h.f.offer(Some(second.at)).await.unwrap();
    b.f.enroll(second.at, &offer.code, Some(offer.card.as_str()))
        .await
        .unwrap();
    b.f.forget_contact(a.ident.id()).await.unwrap();
    assert_eq!(b.f.status().await.unwrap().hub.cursor, 0);
    let id = c.f.send(b.ident.id(), "at the second", None).await.unwrap();
    until_state(&c.f, id, MsgState::Delivered, 10).await;
    assert_eq!(inbox(&b.f, c.ident.id()).await.len(), 1);
}
