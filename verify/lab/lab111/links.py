"""What goes wrong between machines: cut cables, partitions, loss, slow links. All of it on the lab's side of the cables, all of
it gone with the world. A machine's power cut changes none of it: ``apply`` puts it on the new cable before the machine boots.

This kernel has no netem: loss is nftables' ``numgen random``, a slow link is ``tbf``; delay and reorder need a userspace
wire (design.md)."""

from __future__ import annotations

import json
import threading
from dataclasses import dataclass
from typing import TYPE_CHECKING

from .docker import LabError, run

if TYPE_CHECKING:
    from .world import Machine, Network


@dataclass(frozen=True)
class Rule:
    """Frames from one machine to another on one network: dropped, all of them or a share."""

    net: str
    src: str
    dst: str
    percent: int


def ruleset(table: str, rules: list[Rule], port: dict[tuple[str, str], str]) -> str:
    """The nftables text for a world: the table made anew with one line per rule. ``port`` gives the host interface of
    (machine, network); a machine that is off has none, and no line."""
    lines = [f"table bridge {table}", f"delete table bridge {table}"]
    body = []
    for r in rules:
        a, b = port.get((r.src, r.net)), port.get((r.dst, r.net))
        if a and b:
            chance = "" if r.percent >= 100 else f" numgen random mod 100 < {r.percent}"
            body.append(f'    iifname "{a}" oifname "{b}"{chance} counter drop')
    if body:
        lines += [f"table bridge {table} {{", "  chain forward {", "    type filter hook forward priority 0; policy accept;",
                  *body, "  }", "}"]
    return "\n".join(lines) + "\n"


def in_netns(pid: int, *cmd: str, check: bool = True) -> str:
    """A command of the host's in a machine's network namespace, and only that one: the machine need not have the tool."""
    return run(["nsenter", "-t", str(pid), "-n", *cmd], check=check).stdout


class Links:
    """The faults of one world's links."""

    def __init__(self, table: str) -> None:
        self.table = table
        self.rules: list[Rule] = []
        self.machines: dict[str, Machine] = {}
        self.slow: dict[tuple[str, str], int] = {}
        self.out: set[tuple[str, str]] = set()
        self.lock = threading.Lock()

    def port(self, machine: Machine, net: Network) -> tuple[str, str]:
        """The two ends of a machine's cable: the interface inside, and its peer on the host's bridge."""
        ip = machine.ip(net)
        for link in json.loads(in_netns(machine.pid(), "ip", "-j", "addr")):
            if any(a.get("local") == ip for a in link.get("addr_info", [])):
                for host in json.loads(run(["ip", "-j", "link"]).stdout):
                    if host["ifindex"] == link.get("link_index"):
                        return link["ifname"], host["ifname"]
        raise LabError(f"{machine.name} has no interface with {ip}")

    def _forget(self, a: Machine, b: Machine) -> None:
        pair = {a.name, b.name}
        self.rules = [r for r in self.rules if {r.src, r.dst} != pair]

    def _between(self, a: Machine, b: Machine, percent: int) -> None:
        self._forget(a, b)
        for net in a.nets:
            if net in b.nets:
                self.rules += [Rule(net.name, a.name, b.name, percent), Rule(net.name, b.name, a.name, percent)]

    def partition(self, side: list[Machine], other: list[Machine]) -> None:
        """Nobody on one side hears anybody on the other; both sides stay up."""
        for a in side:
            for b in other:
                self._between(a, b, 100)
        self.apply()

    def loss(self, a: Machine, b: Machine, percent: int) -> None:
        """This share of the frames between two machines is lost, each way (0 heals)."""
        self._between(a, b, percent) if percent else self._forget(a, b)
        self.apply()

    def heal(self) -> None:
        """No partition and no loss any more (a cut cable stays cut, a slow link slow)."""
        self.rules = []
        self.apply()

    def cut(self, machine: Machine, net: Network) -> None:
        """The cable is out until ``plug``: the machine sees its link go down."""
        self.out.add((machine.name, net.name))
        self._plugged(machine, net)

    def plug(self, machine: Machine, net: Network) -> None:
        """The cable is back."""
        self.out.discard((machine.name, net.name))
        self._plugged(machine, net)

    def _plugged(self, machine: Machine, net: Network) -> None:
        if machine.running():  # else apply() does it at the next power on
            state = "down" if (machine.name, net.name) in self.out else "up"
            run(["ip", "link", "set", self.port(machine, net)[1], state])

    def rate(self, machine: Machine, net: Network, kbit: int) -> None:
        """The machine's link carries this much each way (0: as fast as it can)."""
        self.slow[machine.name, net.name] = kbit
        if machine.running():
            self._shape(machine, net, kbit)

    def _shape(self, machine: Machine, net: Network, kbit: int) -> None:
        inside, outside = self.port(machine, net)
        here = ["nsenter", "-t", str(machine.pid()), "-n"]
        for prefix, dev in ((here, inside), ([], outside)):
            run([*prefix, "tc", "qdisc", "del", "dev", dev, "root"], check=False)
            if kbit:
                run([*prefix, "tc", "qdisc", "add", "dev", dev, "root", "tbf", "rate", f"{kbit}kbit", "burst", "16kb",
                     "latency", "400ms"])

    def apply(self, booted: Machine | None = None) -> None:
        """Writes the rules; for a machine that just powered on (its host interface is a new one), its cable's state too."""
        with self.lock:
            ports = {}
            named = {name for r in self.rules for name in (r.src, r.dst)}
            for m in [self.machines[name] for name in sorted(named)]:
                if m.running():
                    ports.update({(m.name, n.name): self.port(m, n)[1] for n in m.nets})
            run(["nft", "-f", "-"], stdin=ruleset(self.table, self.rules, ports))
        if booted:
            for net in booted.nets:
                if self.slow.get((booted.name, net.name)):
                    self._shape(booted, net, self.slow[booted.name, net.name])
                self._plugged(booted, net)
