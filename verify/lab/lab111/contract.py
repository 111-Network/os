"""What the specs say an installed node is made of, read from the repo where the repo states it as data."""

from __future__ import annotations

from dataclasses import dataclass

from .images import REPO

BASELINE = REPO / "6-transport/verify/baseline-listeners.txt"
ROOT_OWNED = ("releases", "releases/{version}", "releases/{version}/bin/111", "current", "cache/packages", "receipt.json",
              "state/floor.json")
"""Below /var/lib/111, root's (1-bootstrap/README.md, "On-disk layout": ownership is the security boundary; the daemon can
never modify its own payload, D12)."""
SECRET = {"identity": "700", "identity/keyset": "600", "identity/mnemonic": "600", "identity/counters": "600",
          "secrets": "700"}
"""node111's own, and nobody else may read them."""


@dataclass(frozen=True)
class Listener:
    """A ``listen`` line of the baseline: the ports, when they are open, who holds them."""

    low: int
    high: int
    when: str


@dataclass(frozen=True)
class Baseline:
    """The processes and TCP listeners a node may have with every optional component off."""

    listeners: tuple[Listener, ...]
    processes: dict[str, str]

    def unexpected(self, port: int, running: set[str], fabric: bool) -> str:
        """Why this port may not be open now, or nothing. ``running`` holds the names of ``processes`` that run."""
        for rule in self.listeners:
            if rule.low <= port <= rule.high:
                need = rule.when.removeprefix("child:") if rule.when.startswith("child:") else ""
                if rule.when == "panel":
                    need = "meshmud"
                if (need and need not in running) or (rule.when == "fabric_listen" and not fabric):
                    return f"{port} is only for {rule.when}"
                return ""
        return f"{port} is in no line of baseline-listeners.txt"

    def required(self) -> list[int]:
        """The ports that are always open."""
        return [r.low for r in self.listeners if r.when == "always"]


def baseline(text: str) -> Baseline:
    """Parses 6-transport/verify/baseline-listeners.txt."""
    listeners, processes = [], {}
    for line in text.splitlines():
        words = line.split("#")[0].split()
        if words[:1] == ["listen"]:
            low, _, high = words[1].partition("-")
            listeners.append(Listener(int(low), int(high or low), words[2]))
        elif words[:1] == ["proc"]:
            processes[words[1]] = words[2]
    return Baseline(tuple(listeners), processes)
