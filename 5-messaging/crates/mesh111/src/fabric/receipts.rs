//! §6.1 through §9, the pure part: the delivery receipts a member puts to its
//! home hub. The runtime half is `Core::put_receipts`, `Core::on_item` and
//! `Core::on_receipt_ack`.
//!
//! A receipt is **owed until the hub answers its put**. A connection that
//! dies takes the put with it, so its receipt is owed again and goes out at
//! the next link-up. A receiver that dies loses this state, so the durable
//! half is the cursor it already stores: the cursor stays below the lowest
//! item whose receipt has no answer, the next fetch brings that item again,
//! and the duplicate is acknowledged again (§6.1).
//!
//! What waits here never holds the mailbox up:
//! - only a receipt that was put, or can still be, keeps its item waiting.
//!   One that can never be (a forgotten contact, a request that is pending,
//!   a path too small for the block) settles its items at once, and so does
//!   any answer, a reject included;
//! - the cursor waits for the receipt, the hub's window does not: the
//!   `MAILBOX_COMMIT` waits too, which keeps the items protected at the hub,
//!   but for half a window of items at most ([`HubReceipts::commit_due`]). A
//!   hub that never answers a put still streams everything it holds;
//! - an unanswered put goes again on the hub's next answer to a later one
//!   (`Core::resend_ignored`) or at the next link-up, never on a timer. So
//!   does one that the hub had no room for, at the next link-up only: its
//!   items wait no more.
//!
//! The stored cursor is for a receiver that died. While it lives it asks for
//! what comes after the last item it took ([`HubReceipts::fetch_from`]): from
//! the cursor, a link that dies before the first answer would bring the same
//! items at every link-up and never the ones after them.
//!
//! An item that the store could not write (a full disk) waits the same way,
//! for the fetch that brings it again ([`HubReceipts::failed`]). The commit
//! may pass it: the hub evicts what is committed first, and hands it out
//! until then.
//!
//! One entry per contact, but for the puts in flight: at most
//! [`PUSH_WINDOW`] per contact, which is more than a hub that answers can
//! leave open.

use std::collections::{BTreeMap, VecDeque};

use id111::keyset::NodeId;

use super::{Owed, PutSent};
use crate::mailbox::PUSH_WINDOW;

/// One receipt put to the home hub and not answered.
#[derive(Debug)]
pub(super) struct ReceiptPut {
    pub(super) peer: NodeId,
    pub(super) owed: Owed,
    /// The peer's highest item it answers.
    pub(super) upto: u64,
    pkt_ref: [u8; 16],
    /// Its place among the puts.
    pub(super) sent: PutSent,
}

/// The items of one sender that wait for its receipt's answer.
#[derive(Debug, Clone, Copy)]
struct Waits {
    low: u64,
    high: u64,
}

/// The member's receipts at one home hub (module doc).
#[derive(Debug, Default)]
pub(super) struct HubReceipts {
    /// The hub whose custody sequences the fields below are.
    hub: Option<NodeId>,
    /// The highest item taken from it.
    high: u64,
    /// Items taken since `high` was last committed.
    uncommitted: usize,
    /// The lowest item taken from it that the store could not write.
    failed: Option<u64>,
    /// `high` when a fetch asked for the failed one again.
    asked: Option<u64>,
    /// It was asked for at once since the last link-up.
    asked_at_once: bool,
    waits: BTreeMap<NodeId, Waits>,
    /// To put at the next flush that finds the hub.
    owed: BTreeMap<NodeId, Owed>,
    /// The hub had no room for them: owed again at the next link-up.
    refused: BTreeMap<NodeId, Owed>,
    /// A put was not written in this round: the rest wait for the next event.
    pub(super) paused: bool,
    /// In the order they went out.
    puts: VecDeque<ReceiptPut>,
}

impl HubReceipts {
    /// Another hub counts its items afresh; what is owed goes to it.
    pub(super) fn at(&mut self, hub: NodeId) {
        if self.hub != Some(hub) {
            self.lost(|_| true);
            self.link_up();
            *self = HubReceipts {
                hub: Some(hub),
                owed: std::mem::take(&mut self.owed),
                ..HubReceipts::default()
            };
        }
    }

    pub(super) fn owe(&mut self, peer: NodeId, owed: Owed) {
        self.owed.entry(peer).or_default().merge(owed);
    }

    /// As [`HubReceipts::owe`], for one older than what is owed now.
    fn owe_older(&mut self, peer: NodeId, mut older: Owed) {
        if let Some(newer) = self.owed.remove(&peer) {
            older.merge(newer);
        }
        self.owed.insert(peer, older);
    }

    pub(super) fn is_owed(&self) -> bool {
        !self.owed.is_empty() && !self.paused
    }

    /// The hub has no room for the receipt of `peer` now.
    pub(super) fn refuse(&mut self, peer: NodeId, owed: Owed) {
        self.refused.entry(peer).or_default().merge(owed);
    }

    /// A link-up: what the hub had no room for is owed again, and the last
    /// commit may have been lost with the link before.
    pub(super) fn link_up(&mut self) {
        self.uncommitted = self.uncommitted.max(1);
        self.asked_at_once = false;
        for (peer, owed) in std::mem::take(&mut self.refused) {
            self.owe_older(peer, owed);
        }
    }

    /// `peer` was forgotten: nothing is owed to it.
    pub(super) fn drop_peer(&mut self, peer: &NodeId) {
        self.owed.remove(peer);
        self.refused.remove(peer);
        self.puts.retain(|p| p.peer != *peer);
    }

    /// Where a fetch from `hub` starts: after the last item taken, but below
    /// one that failed.
    pub(super) fn fetch_from(&mut self, hub: &NodeId) -> u64 {
        if self.hub != Some(*hub) {
            return 0;
        }
        let Some(f) = self.failed else {
            return self.high;
        };
        self.asked = Some(self.high);
        f.saturating_sub(1)
    }

    /// Item `seq` arrives from `hub`. Whether it is one to take, and not the
    /// copy of one that was taken before.
    ///
    /// Items of the old stream are still on their way when a fetch asks for a
    /// failed one, and all of them are above what was taken by then. The
    /// first that is not opens the new stream: everything from there comes
    /// again (the failed one itself, unless the hub holds it no more).
    pub(super) fn arrives(&mut self, hub: &NodeId, seq: u64) -> bool {
        if self.hub != Some(*hub) {
            return true;
        }
        if self.asked.is_some_and(|seen| seq <= seen) {
            self.high = seq.saturating_sub(1);
            self.uncommitted = 0;
            self.failed = None;
            self.asked = None;
        }
        seq > self.high
    }

    /// The store could not write item `seq`, just taken: the cursor stays
    /// below it and the next fetch brings it again. What comes after it is
    /// taken all the same.
    pub(super) fn failed(&mut self, seq: u64) {
        self.failed = Some(self.failed.map_or(seq, |f| f.min(seq)));
    }

    /// The store wrote an item. Whether to ask at once for the one it could
    /// not write before: once per link-up, or an item that fails every time
    /// (a bad spot on the disk) would have the hub stream without end.
    pub(super) fn ask_at_once(&mut self) -> bool {
        self.failed.is_some() && !std::mem::replace(&mut self.asked_at_once, true)
    }

    /// Everything owed now, to put to `hub`.
    pub(super) fn take_owed(&mut self, hub: NodeId) -> BTreeMap<NodeId, Owed> {
        self.at(hub);
        std::mem::take(&mut self.owed)
    }

    /// Item `seq` was taken from `hub`, in its order; `receipt`: whom it owes
    /// one, and what.
    pub(super) fn taken(&mut self, hub: NodeId, seq: u64, receipt: Option<(NodeId, Owed)>) {
        self.at(hub);
        self.high = self.high.max(seq);
        self.uncommitted += 1;
        if let Some((peer, owed)) = receipt {
            let w = self.waits.entry(peer).or_insert(Waits {
                low: seq,
                high: seq,
            });
            w.low = w.low.min(seq);
            w.high = w.high.max(seq);
            self.owe(peer, owed);
        }
    }

    /// The receipt of `peer` went out as the custody item `pkt_ref`.
    pub(super) fn put(&mut self, peer: NodeId, owed: Owed, pkt_ref: [u8; 16], sent: PutSent) {
        if self.puts.iter().filter(|p| p.peer == peer).count() >= PUSH_WINDOW {
            // The newer ones answer everything the oldest did.
            if let Some(i) = self.puts.iter().position(|p| p.peer == peer) {
                self.puts.remove(i);
            }
        }
        self.puts.push_back(ReceiptPut {
            peer,
            owed,
            upto: self.waits.get(&peer).map_or(0, |w| w.high),
            pkt_ref,
            sent,
        });
    }

    /// The hub answered the put of `pkt_ref`. An older put of the same
    /// receipt has nothing to add (a block is built from the whole receive
    /// state, as many ranges of it as fit), but for a strong receipt of its
    /// own.
    pub(super) fn answered(&mut self, pkt_ref: &[u8; 16]) -> Option<ReceiptPut> {
        let i = self.puts.iter().position(|p| p.pkt_ref == *pkt_ref)?;
        let put = self.puts.remove(i)?;
        self.puts.retain(|p| {
            p.peer != put.peer || p.sent.nth > put.sent.nth || !p.owed.strong.is_empty()
        });
        Some(put)
    }

    /// The puts `gone` picks were lost: their receipts are owed again.
    pub(super) fn lost(&mut self, gone: impl Fn(&PutSent) -> bool) {
        let (gone, kept): (VecDeque<_>, _) = std::mem::take(&mut self.puts)
            .into_iter()
            .partition(|p| gone(&p.sent));
        self.puts = kept;
        // The newest first: each one is older than what is owed by then.
        for p in gone.into_iter().rev() {
            self.owe_older(p.peer, p.owed);
        }
    }

    /// No item of `peer` up to `upto` waits any more. Whether the cursor may
    /// move for it.
    pub(super) fn settle(&mut self, peer: &NodeId, upto: u64) -> bool {
        let before = self.reach();
        match self.waits.get_mut(peer) {
            Some(w) if w.high > upto => w.low = w.low.max(upto + 1),
            Some(_) => {
                self.waits.remove(peer);
            }
            None => {}
        }
        self.reach() > before
    }

    /// How far the stored cursor may go: everything taken, but nothing from
    /// the lowest item that waits or failed.
    pub(super) fn reach(&self) -> u64 {
        let low = self.waits.values().map(|w| w.low).chain(self.failed).min();
        low.map_or(self.high, |l| self.high.min(l.saturating_sub(1)))
    }

    /// The `MAILBOX_COMMIT` due now: everything taken, once no receipt waits
    /// and no item failed, or half the hub's window is taken.
    pub(super) fn commit_due(&mut self) -> Option<u64> {
        let after = if self.waits.is_empty() && self.failed.is_none() {
            1
        } else {
            PUSH_WINDOW / 2
        };
        (self.uncommitted >= after).then(|| {
            self.uncommitted = 0;
            self.high
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::MsgSeq;
    use crate::link::PeerAddr;
    use crate::test_double::TestSealer;

    /// Lost puts are owed again as they were made: the newest packet is the
    /// one to acknowledge.
    #[test]
    fn lost_puts_leave_the_newest_packet_owed() {
        let id = |l: &str| TestSealer::from_label(l).node_id_value();
        let (hub, bob) = (id("hub"), id("bob"));
        let owed = |n| Owed {
            acked: Some(MsgSeq::new(1, n)),
            strong: Vec::new(),
        };
        let mut r = HubReceipts::default();
        for n in 1..=3u32 {
            r.taken(hub, n.into(), Some((bob, owed(n))));
            for (peer, o) in r.take_owed(hub) {
                let ck = (0, PeerAddr::Opaque(Vec::new()));
                let nth = n.into();
                r.put(peer, o, [n as u8; 16], PutSent { ck, nth });
            }
        }
        r.lost(|p| p.nth < 3);
        assert_eq!(r.puts.len(), 1);
        assert_eq!(r.owed[&bob].acked, Some(MsgSeq::new(1, 2)));
        r.owe(bob, owed(4));
        r.lost(|_| true);
        assert_eq!(r.owed[&bob].acked, Some(MsgSeq::new(1, 4)));
        assert_eq!((r.fetch_from(&hub), r.fetch_from(&bob)), (3, 0));
        assert_eq!(r.reach(), 0);
    }
}
