"""A 111 node as its owner and its neighbours see it: the one command, the CLI, the API, its event stream."""

from __future__ import annotations

import json
import secrets
import subprocess
import tempfile
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from typing import Any

from .docker import LabError, clean_env
from .release import MIRROR_URL
from .world import Container, Machine

API = "http://127.0.0.1:11180"
ONE_LINE = "curl -fsSL http://install.111.network/install.sh | sh"
"""The documented line. ``http`` for ``https``: the lab has no certificate a node would trust (README.md)."""


@dataclass
class Response:
    """An HTTP answer; status 0 when there was none (``text`` then says why)."""

    status: int
    headers: dict[str, str] = field(default_factory=dict)
    text: str = ""

    @property
    def json(self) -> Any:
        """The body, or None when it is no JSON."""
        try:
            return json.loads(self.text)
        except ValueError:
            return None

    def __str__(self) -> str:
        return f"{self.status} {self.text[:500]}"


def parse_response(raw: str) -> Response:
    """``curl -i``'s output: the last header block (after any ``100 Continue``) and the body."""
    while True:
        head, _, body = raw.partition("\r\n\r\n")
        lines = head.split("\r\n")
        parts = lines[0].split(" ", 2)
        if len(parts) < 2 or not parts[1].isdigit():
            return Response(0, text=raw)
        if parts[1] != "100":
            break
        raw = body
    headers = {k.strip().lower(): v.strip() for k, _, v in (ln.partition(":") for ln in lines[1:])}
    return Response(int(parts[1]), headers, body)


def call(box: Container, method: str, url: str, body: Any = None, headers: dict[str, str] | None = None,
         timeout: int = 20) -> Response:
    """An HTTP request from a machine (its curl): to its own node, or over the LAN to another's."""
    data = body if isinstance(body, (str, bytes)) or body is None else json.dumps(body)
    sent = {"Content-Type": "application/json"} if data is not None else {}
    flags = [f for k, v in (sent | (headers or {})).items() for f in ("-H", f"{k}: {v}")]
    if data is not None:
        flags += ["--data-binary", "@-"]
    got = box.exec("curl", "-sS", "-i", "--path-as-is", "--max-time", str(timeout), "-X", method, *flags, url, stdin=data,
                   timeout=timeout + 20)
    return parse_response(got.stdout) if got.returncode == 0 else Response(0, text=got.stderr.strip())


class Events:
    """A node's event stream, captured from the moment it opens until ``stop``."""

    def __init__(self, node: Node) -> None:
        self.node, self.mark, self.last = node, f"lab111-sse-{secrets.token_hex(4)}", ""
        self.file = tempfile.TemporaryFile()
        self.proc = subprocess.Popen(["docker", "exec", node.m.container, "curl", "-sN", "-A", self.mark,
                                      f"{API}/api/v1/events"], stdout=self.file, stderr=subprocess.DEVNULL,
                                     stdin=subprocess.DEVNULL, env=clean_env(), start_new_session=True)

    def all(self, name: str = "") -> list[dict[str, Any]]:
        """The data of every event so far (of one name)."""
        if not self.file.closed:
            self.file.seek(0)
            self.last = self.file.read().decode("utf-8", "replace")
        return parse_events(self.last, name)

    def stop(self) -> None:
        """Closes the stream (killing the client would leave the curl inside)."""
        if self.node.m.running():
            self.node.m.exec("pkill", "-f", self.mark)
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self.all()
        self.file.close()


def parse_events(text: str, name: str = "") -> list[dict[str, Any]]:
    """The JSON data of the complete frames of an event stream."""
    out = []
    for frame in text.replace("\r\n", "\n").split("\n\n")[:-1]:
        kind, data = "message", []
        for line in frame.split("\n"):
            key, _, value = line.partition(":")
            value = value.removeprefix(" ")
            if key == "event":
                kind = value
            elif key == "data":
                data.append(value)
        if data and (not name or kind == name):
            try:
                out.append({"event": kind} | json.loads("\n".join(data)))
            except (ValueError, TypeError):
                out.append({"event": kind, "raw": "\n".join(data)})
    return out


class Node:
    """111 on one machine."""

    def __init__(self, machine: Machine) -> None:
        self.m = machine
        self._id = ""

    def __repr__(self) -> str:
        return self.m.name

    # -- installing ----------------------------------------------------------------------------------------------

    def install(self, version: str = "", line: str = ONE_LINE, timeout: float = 600) -> subprocess.CompletedProcess[str]:
        """The one command, typed by the machine's person, who may sudo. The variables are the documented overrides of
        the shim and the installer; without them both ask GitHub first."""
        version = version or self.m.exec("curl", "-fsSL", "http://install.111.network/install.sh", check=True
                                         ).stdout.split('SHIM_VERSION="', 1)[1].split('"', 1)[0]
        return self.m.sh(line, user="lab", timeout=timeout, env=self.overrides(version))

    @staticmethod
    def overrides(version: str) -> dict[str, str]:
        """Where a lab install looks instead of GitHub and https://install.111.network."""
        return {"SHIM111_BASE_URL": f"http://install.111.network/v{version}",
                "NODE111_MANIFEST_BASE": f"{MIRROR_URL}/stable", "NODE111_PROBE_204": f"{MIRROR_URL}/204"}

    # -- the CLI and the API -------------------------------------------------------------------------------------

    def cli(self, *args: str, sudo: bool = False, timeout: float = 60) -> subprocess.CompletedProcess[str]:
        """``111 ARGS`` as the machine's person."""
        return self.m.exec(*(["sudo"] if sudo else []), "/usr/local/bin/111", *args, user="lab", timeout=timeout)

    def api(self, method: str, path: str, body: Any = None, **kw: Any) -> Response:
        """A request over the node's loopback (its owner's session)."""
        return call(self.m, method, f"{API}/api/v1{path}", body, **kw)

    def get(self, path: str, absent: Any = None) -> Any:
        """The JSON of a GET that must answer 200, or ``absent``, when that is given, for a 404. Any other answer raises: a node
        that does not answer is not one that has nothing."""
        got = self.api("GET", path)
        if got.status == 404 and absent is not None:
            return absent
        if got.status != 200 or got.json is None:
            raise LabError(f"{self.m.name}: GET {path} answered {got}")
        return got.json

    def events(self) -> Events:
        """Opens the event stream."""
        return Events(self)

    def id(self) -> str:
        """Its NodeId, in hex."""
        if not self._id:
            self._id = self.get("/status")["node"]["node_id"]
        return self._id

    def hub(self) -> dict[str, Any]:
        """The hub side of its fabric: enrolled, reachable, or its own members."""
        return self.get("/fabric")["hub"]

    # -- people and messages -------------------------------------------------------------------------------------

    def card(self) -> str:
        """Its card: what a contact scans or pastes."""
        return self.get("/contacts/me/card")["text"]

    def add(self, **who: str) -> Response:
        """Adds a contact by ``card=`` or by ``node_id=``."""
        return self.api("POST", "/contacts", who)

    def contact(self, peer: str) -> dict[str, Any]:
        """A contact, or ``{}`` while there is none."""
        return self.get(f"/contacts/{peer}", {})

    def send(self, peer: str, text: str) -> str:
        """Queues a message; its id."""
        got = self.api("POST", "/messages", {"to": peer, "text": text})
        if got.status != 202:
            raise LabError(f"{self.m.name}: POST /messages answered {got}")
        return got.json["id"]

    def thread(self, peer: str) -> list[dict[str, Any]]:
        """The newest 500 messages with a peer, in the node's own order (none while there is no thread)."""
        return self.get(f"/messages/threads/{peer}?limit=500", {"messages": []})["messages"]

    def heard(self, peer: str) -> list[str]:
        """The texts that came from a peer, in order."""
        return [m["text"] for m in self.thread(peer) if m["dir"] == "in"]

    def states(self, peer: str, ids: list[str]) -> dict[str, int]:
        """How many of these own messages are in which state."""
        out: dict[str, int] = {}
        for m in self.thread(peer):
            if m["id"] in ids:
                key = m["state"] + (f" ({m['reason_code']})" if m["reason_code"] else "")
                out[key] = out.get(key, 0) + 1
        return out

    def all_in(self, peer: str, ids: list[str], *states: str) -> tuple[bool, dict[str, int]]:
        """For ``Checks.until`` and ``stays``: every one of these own messages is there and in one of ``states``."""
        seen = self.states(peer, ids)
        return sum(n for k, n in seen.items() if k.split(" ")[0] in states) == len(ids), seen

    def configure_fabric(self, change: Callable[[dict[str, Any]], None]) -> None:
        """Edits ``fabric/settings`` by hand, the documented way for what no API sets (direct ``peers``): the daemon
        stopped, the file still its own and nobody else's."""
        path = "/var/lib/111/fabric/settings"
        self.m.exec("systemctl", "stop", "111node", check=True)
        have = self.m.exec("cat", path)
        settings = json.loads(have.stdout) if have.returncode == 0 else {"schema": 1}
        change(settings)
        self.m.write(path, json.dumps(settings), "0600", "node111:node111")
        self.m.exec("systemctl", "start", "111node", timeout=120, check=True)


def install_all(nodes: list[Node], version: str = "") -> dict[str, str]:
    """The one command on several machines at once. What went wrong, by machine (empty when nothing did)."""
    pool = ThreadPoolExecutor(len(nodes))
    try:
        done = list(pool.map(lambda n: n.install(version), nodes))
    finally:  # when this is stopped it does not wait for the others: the machines go, and the installs with them
        pool.shutdown(wait=False, cancel_futures=True)
    return {str(n): (got.stdout + got.stderr)[-1500:] for n, got in zip(nodes, done, strict=True) if got.returncode}
