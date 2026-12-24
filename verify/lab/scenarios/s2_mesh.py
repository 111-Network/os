"""S2: a home hub, two members and a stranger; every message arrives once, in order, and its sender knows."""

from __future__ import annotations

import re
import shlex

from lab111.checks import Checks, shows
from lab111.node import Node, install_all
from lab111.world import World

TITLE = "mesh: enrol with a hub, write directly and through its custody, a recipient that was off, a stranger"
IMAGES = ["debian", "fedora", "arch"]
MEMORY = 2.125


def exactly(c: Checks, to: Node, sender: str, texts: list[str], what: str) -> None:
    """The recipient's thread holds these texts from ``sender``: each once, in the order they were written."""
    heard = to.heard(sender)
    c.equal([t for t in heard if t in set(texts)], texts, f"{what}: each arrived once, in the order it was written")


def write(c: Checks, a: Node, b: Node, texts: list[str], what: str, deadline: float = 60) -> None:
    """``a`` writes, ``b`` gets it, ``a`` learns that it did."""
    ids = [a.send(b.id(), t) for t in texts]
    c.until(lambda: a.all_in(b.id(), ids, "delivered"), f"{what}: every message is acknowledged by {b}", deadline)
    exactly(c, b, a.id(), texts, what)


def enrolled(hub: Node) -> tuple[list[str], int]:
    """The hub's members: those it lists, and how many it counts."""
    return sorted(k["node_id"] for k in hub.get("/contacts")["contacts"] if k["trust"] == "enrolled"), hub.hub()["members"]


def enrol(c: Checks, hub: Node, members: list[Node], outsider: Node) -> None:
    """What the two owners type: an offer on the hub, the line it prints on the member. A line works once."""
    c.phase("enrol")
    before = {s[2] for s in hub.m.listeners()}
    c.that(11183 not in before, "the hub's LAN port is closed until it is a hub", sorted(before))
    said = hub.api("PATCH", "/fabric/settings", {"hub_role": True})
    c.need(said.status == 200, "the hub takes the hub role", said)
    c.until(lambda: (any(s[2] == 11183 for s in hub.m.listeners()), hub.m.listeners()), "its LAN port opens at once", 15)
    line = ""
    for n in members:
        offer = hub.cli("fabric", "offer").stdout
        found = re.search(r"^On the member: (111 fabric enroll .+)$", offer, re.M)
        c.need(found, f"111 fabric offer prints the line for {n}", offer)
        line = found[1]
        c.that(f"{hub.m.ip()}:11183" in offer, "with the hub's LAN address in it", offer)
        got = n.m.exec("/usr/local/bin/111", *shlex.split(line)[1:], user="lab")
        c.that(got.returncode == 0 and "Enrolled with hub" in got.stdout, f"{n} enrols with it", got.stdout + got.stderr)
    want = sorted(n.id() for n in members), len(members)
    c.equal(enrolled(hub), want, "the hub's members are these two and nobody else, and it counts them")
    # from a node that has no hub yet: one that has is turned away by itself, and the offer never reaches the hub
    again = outsider.m.exec("/usr/local/bin/111", *shlex.split(line)[1:], user="lab")
    c.that(again.returncode != 0 and "The hub refused the enrollment" in again.stdout + again.stderr,
           f"the hub refuses {outsider} with an offer that is spent", again.stdout + again.stderr)
    c.that(not outsider.hub()["enrolled"], f"{outsider} has no hub", outsider.hub())
    c.equal(enrolled(hub), want, "and the hub's members are the same")
    for n in members:
        c.until(shows(n.hub, "reachable"), f"{n} reaches its hub", 30)


def contacts(c: Checks, a: Node, b: Node) -> None:
    """The two ways in that need no network of their own: a card, and an address the hub knows."""
    c.phase("contacts")
    got = a.add(card=b.card())
    c.that(got.status == 200 and got.json["has_key"] and got.json["trust"] == "oob", f"{a} pastes {b}'s card", got)
    got = b.add(node_id=a.get("/status")["node"]["bech32"])
    c.that(got.status == 200, f"{b} types {a}'s address", got)
    c.until(shows(lambda: b.contact(a.id()), "has_key"), "and the hub hands it the card", 30)


def custody(c: Checks, hub: Node, a: Node, b: Node) -> None:
    """The hub keeps what the recipient cannot take: off by a power cut, then cut off by a broken link."""
    c.phase("the recipient is off")
    b.m.power_cut()
    texts = [f"while you were off {i:02}" for i in range(20)]
    ids = [a.send(b.id(), t) for t in texts]
    c.until(lambda: a.all_in(b.id(), ids, "relayed"), "the hub has every message, and the sender knows it", 60)
    c.that(hub.get("/fabric")["custody"]["count"] >= len(texts), "the hub counts them", hub.get("/fabric")["custody"])
    b.m.power_on()
    c.until(lambda: a.all_in(b.id(), ids, "delivered"), f"{b} is on again: every message is acknowledged", 120)
    exactly(c, b, a.id(), texts, "after the power cut")

    c.phase("the recipient is cut off")
    links = a.m.world.links
    links.partition([b.m], [a.m, hub.m])
    c.control(b.m.exec("ping", "-c", "1", "-W", "2", hub.m.ip()).returncode != 0, "no frame crosses the partition")
    texts = [f"while you were cut off {i:02}" for i in range(5)]
    ids = [a.send(b.id(), t) for t in texts]
    mine = [f"written on the far side {i:02}" for i in range(5)]
    own = [b.send(a.id(), t) for t in mine]
    c.stays(lambda: a.all_in(b.id(), ids, "queued", "sent", "relayed"),
            "every message is there, and none is called delivered meanwhile", 5)
    links.heal()
    c.until(lambda: a.all_in(b.id(), ids, "delivered"), f"the link is back: {b} acknowledges every message", 150)
    c.until(lambda: b.all_in(a.id(), own, "delivered"), f"and {a} those of the far side", 60)
    exactly(c, b, a.id(), texts, "after the partition")
    exactly(c, a, b.id(), mine, "from the far side")


def direct(c: Checks, hub: Node, a: Node, b: Node) -> None:
    """Without the hub: two members that know each other's address."""
    c.phase("directly, the hub off")
    got = a.api("PATCH", "/fabric/settings", {"listen_lan": True})
    c.that(got.status == 200, f"{a} opens its LAN port", got)
    b.configure_fabric(lambda s: s.update(peers=[{"node_id": a.id(), "address": f"{a.m.ip()}:11183"}]))
    hub.m.power_cut()
    write(c, b, a, [f"direct there {i}" for i in range(5)], f"{b} to {a}")
    write(c, a, b, [f"direct back {i}" for i in range(5)], f"{a} to {b}")
    c.that(not hub.m.running(), "control: the hub was off all along")
    hub.m.power_on()
    c.until(shows(a.hub, "reachable"), "the hub is back and reachable", 150)


def stranger(c: Checks, a: Node, s: Node) -> None:
    """Somebody a has never heard of writes first."""
    c.phase("a stranger")
    c.equal(a.contact(s.id()), {}, f"{a} does not know them")
    events = a.events()
    try:
        s.configure_fabric(lambda f: f.update(peers=[{"node_id": a.id(), "address": f"{a.m.ip()}:11183"}]))
        got = s.add(card=a.card())
        c.need(got.status == 200, "the stranger has the card", got)
        text = "hello, we met at the market"
        sent = [s.send(a.id(), text)]
        seen = c.until(shows(lambda: a.contact(s.id()), "request"), "it arrives as a request", 60)
        c.that(seen.get("trust") == "tofu", "on trust of first use only", seen)
        c.stays(lambda: s.all_in(a.id(), sent, "sent"), "the stranger is not told that it arrived", 5)
        got = a.api("PATCH", f"/contacts/{s.id()}", {"accept": True})
        c.that(got.status == 200 and got.json["request"] is False, f"{a} accepts", got)
        c.until(lambda: s.all_in(a.id(), sent, "delivered"), "now they are told", 60)
        exactly(c, a, s.id(), [text], "the request")
        write(c, a, s, ["yes, I remember"], "the answer")
        kinds = {(e["event"], e.get("change")) for e in events.all()}
        c.that({("contact", "request"), ("message", "request")} <= kinds, "the dashboard's stream announced both", kinds)
    finally:
        events.stop()


def run(w: World, c: Checks) -> None:
    """One LAN, four machines."""
    lan = w.lan("lan-a")
    w.channel([lan])
    hub, a, b, s = (Node(w.machine(name, distro, [lan])) for name, distro in
                    (("hub", "debian"), ("a1", "fedora"), ("a2", "arch"), ("visitor", "debian")))
    c.phase("four machines")
    c.need(not (bad := install_all([hub, a, b, s])), "111 is installed on all four", bad)
    c.equal(len({n.id() for n in (hub, a, b, s)}), 4, "four identities")
    enrol(c, hub, [a, b], s)
    contacts(c, a, b)
    c.phase("through the hub")
    write(c, a, b, [f"hello {i}" for i in range(5)], f"{a} to {b}")
    write(c, b, a, [f"hello back {i}" for i in range(5)], f"{b} to {a}")
    custody(c, hub, a, b)
    direct(c, hub, a, b)
    stranger(c, a, s)
    c.phase("in the end")
    for n, peer in ((a, b), (b, a)):
        heard = n.heard(peer.id())
        c.that(len(heard) == len(set(heard)), f"{n} holds no message twice ({len(heard)} from {peer})", heard)
