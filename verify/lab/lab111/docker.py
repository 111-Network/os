"""Docker, called with an environment that holds nothing of the box: no token, no proxy, no credential store. Two daemons: the
box's, which only ``lab.py images`` and the copy of what it built need, and the lab's own (daemon.py), where the machines are."""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from typing import Any

LABEL = "111lab"
"""On everything the lab makes. ``111lab=<run>`` is a world's, ``111lab=images`` an image's."""


_own = ""  # the lab's own daemon, once joined


class LabError(Exception):
    """The lab itself cannot go on (never a verdict about the product)."""


def home() -> Path:
    """Where the lab keeps what outlives a run (releases, the package mirror): never in the tree."""
    named = os.environ.get("LAB111_HOME")
    return Path(named) if named else Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "111lab"


def use(host: str) -> None:
    """The daemon every call goes to from here on: the lab's own, by its address ("" for the box's again)."""
    global _own
    _own = host


def ours() -> bool:
    """Whether calls go to the lab's own daemon."""
    return bool(_own)


def clean_env(box: bool = False) -> dict[str, str]:
    """What the docker client gets: where to find it and which daemon (``box``: the box's in any case). An empty config, so
    that neither a credential helper nor a ``proxies`` block of the user's reaches a build or a container."""
    empty = home() / "docker-config"
    empty.mkdir(parents=True, exist_ok=True, mode=0o700)
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "DOCKER_CONFIG": str(empty), "HOME": str(empty)}
    host = os.environ.get("DOCKER_HOST", "") if box or not _own else _own
    return env | ({"DOCKER_HOST": host} if host else {})


def run(cmd: list[str], *, stdin: str | bytes | None = None, timeout: float = 60, check: bool = True,
        env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    """One command, its output as text. A non-zero exit is a LabError unless ``check`` is off; a timeout always is. In a
    session of its own: a signal to the lab's group is the lab's to act on, not this command's."""
    data = stdin.encode() if isinstance(stdin, str) else stdin
    try:
        got = subprocess.run(cmd, input=data, stdin=subprocess.DEVNULL if data is None else None, capture_output=True,
                             timeout=timeout, env=env or clean_env(), check=False, start_new_session=True)
    except FileNotFoundError as e:
        raise LabError(f"{cmd[0]} is not installed") from e
    except subprocess.TimeoutExpired as e:
        raise LabError(f"no answer in {timeout:.0f} s: {' '.join(cmd)[:300]}") from e
    out = subprocess.CompletedProcess(cmd, got.returncode, got.stdout.decode("utf-8", "replace"),
                                      got.stderr.decode("utf-8", "replace"))
    if check and out.returncode != 0:
        said = (out.stderr.strip() or out.stdout.strip())[-800:]
        raise LabError(f"exit {out.returncode}: {' '.join(cmd)[:300]}\n{said}")
    return out


def docker(*args: str, box: bool = False, **kw: Any) -> subprocess.CompletedProcess[str]:
    """``docker ARGS`` (``run``'s keywords), in the lab's daemon once it is joined; ``box``: in the box's."""
    return run(["docker", *args], env=clean_env(box), **kw)


def ids(kind: str, label: str) -> list[str]:
    """The ids of what carries ``label`` (``111lab`` or ``111lab=<run>``): containers, networks, volumes or images."""
    verb = {"container": ["ps", "-a", "--no-trunc"], "network": ["network", "ls", "--no-trunc"],
            "volume": ["volume", "ls"], "image": ["image", "ls", "--no-trunc"]}[kind]
    out = docker(*verb, "-q", "--filter", f"label={label}").stdout.split()
    return list(dict.fromkeys(out))


def inspect(kind: str, *names: str) -> list[dict[str, Any]]:
    """``docker <kind> inspect`` as objects."""
    return json.loads(docker(kind, "inspect", *names).stdout) if names else []


def exists(kind: str, name: str) -> bool:
    """Whether docker knows this container, network or image."""
    return docker(kind, "inspect", name, check=False).returncode == 0
