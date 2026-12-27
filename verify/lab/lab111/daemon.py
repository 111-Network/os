"""The lab's own docker daemon: root of a machine is nobody on the box, and the box's network is not there at all.

systemd needs CAP_SYS_ADMIN, and a root that has it owns the box as long as the two share their users: one ``mount -t proc``
shows it the kernel's settings, writable. Docker maps users per daemon, so the lab runs one (``--userns-remap``), in a network
namespace without an uplink; its bridges and firewall lines are in there with it and go with it.

Who uses it holds a shared lock. A guardian waits for the exclusive one: the kernel gives it that when the last user is gone,
however it went (SIGKILL included). It removes the worlds nobody kept, stops the daemon and ends."""

from __future__ import annotations

import fcntl
import grp
import os
import pwd
import signal
import subprocess
import sys
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import IO

from .docker import LabError, docker, home, use

SHIFT = 1_111_000_000
"""Uid and gid 0 of a machine, as the box counts, and 65536 from there. Nobody's: distros hand out ranges from 100000 up."""
WIDTH = 65536
ENTRY = Path(__file__).resolve().parents[1] / "lab.py"
START = """set -eu
mount --bind "$1/subid" /etc/subuid
mount --bind "$1/subid" /etc/subgid
if [ -d /run/containerd ]; then mount -t tmpfs tmpfs /run/containerd; fi
mkdir -p /run/111lab
mount -t tmpfs -o mode=755 tmpfs /run/111lab
mkdir /run/111lab/data /run/111lab/exec
mount --bind "$1/data" /run/111lab/data
ip link set lo up
exec dockerd --config-file "$1/daemon.json" --host "unix://$1/sock" --pidfile "$1/pid" --userns-remap "$2" \\
  --data-root /run/111lab/data --exec-root /run/111lab/exec --bridge none --log-level warn
"""
"""In a mount and a network namespace of its own: the box's /etc/subuid stays as it is, a containerd of the box's is not found,
the store is under a path every user may pass (the lab's home may be in a private folder), the sockets under a short one."""

_lock: IO[str] | None = None
_box = -1


def folder() -> Path:
    """What the daemon keeps: its store, its socket, the lock, the runs. Root's alone, since the socket is root."""
    out = home() / "docker"
    for d in (out, out / "data", out / "runs"):
        d.mkdir(parents=True, exist_ok=True, mode=0o755 if d.name == "data" else 0o700)
    return out


def pid() -> int:
    """The daemon's process, 0 when it is off (a number alone may be somebody else's by now)."""
    sock = folder() / "sock"
    try:
        n = int((folder() / "pid").read_text())
        return n if str(sock).encode() in Path(f"/proc/{n}/cmdline").read_bytes() else 0
    except (OSError, ValueError):
        return 0


def join(tidy: Callable[[], None]) -> None:
    """From here on this process talks to the lab's daemon and is in its network; starts it when it is off. ``tidy`` removes
    what a dead run left, and is called while nobody else is here."""
    global _lock, _box
    if _box < 0:
        _box = os.open("/proc/self/ns/net", os.O_RDONLY)
    _lock = open(folder() / "lock", "a", encoding="utf-8")
    while True:
        alone = _take(fcntl.LOCK_EX | fcntl.LOCK_NB)
        if alone:
            if not pid():
                _start()
            _enter()
            tidy()
        _take(fcntl.LOCK_SH)
        if pid():  # else its last user left in between, and it went with them
            break
    _enter()
    if alone:
        _spawn([sys.executable, "-I", "-B", str(ENTRY), "guard"], "guard.log").returncode = 0  # nobody waits for it


def leave(tidy: Callable[[], None], kept: Callable[[], bool]) -> None:
    """Done with it. Returns when all is cleaned up, or at once when somebody else still needs the daemon."""
    global _lock
    if _lock:
        _lock.close()
        time.sleep(0.2)  # the guardian is waiting: it goes first
        _lock = open(folder() / "lock", "a", encoding="utf-8")
        try:
            if _take(fcntl.LOCK_EX | fcntl.LOCK_NB):  # it is done, or a signal came before there was one
                _last(tidy, kept)
            else:
                _take(fcntl.LOCK_SH)
        finally:
            _lock.close()
            _lock = None


def guard(tidy: Callable[[], None], kept: Callable[[], bool]) -> None:
    """The guardian (``lab.py guard``, started by ``join``)."""
    with open(folder() / "lock", "a", encoding="utf-8") as f:
        fcntl.flock(f, fcntl.LOCK_EX)
        _last(tidy, kept)


def _last(tidy: Callable[[], None], kept: Callable[[], bool]) -> None:
    """What the last one here does: removes what nobody kept, and stops the daemon unless something was."""
    try:
        if pid():
            _enter()
            tidy()
    finally:
        if not kept():
            stop()


def stop() -> None:
    """Stops the daemon and, with it, whatever still runs in it."""
    use("")
    n = pid()
    if n:
        os.kill(n, signal.SIGTERM)
        end = time.monotonic() + 60
        while pid():
            if time.monotonic() > end:
                raise LabError(f"the lab's docker daemon ({n}) does not stop")
            time.sleep(0.1)


@contextmanager
def box_network() -> Iterator[None]:
    """The box's own network, for this thread: to see its addresses, to listen where a leak would arrive."""
    os.setns(_box, os.CLONE_NEWNET)
    try:
        yield
    finally:
        _enter()


def _take(how: int) -> bool:
    try:
        fcntl.flock(_lock, how)  # type: ignore[arg-type]
    except BlockingIOError:
        return False
    return True


def _enter() -> None:
    use(f"unix://{folder() / 'sock'}")
    ns = os.open(f"/proc/{pid()}/ns/net", os.O_RDONLY)
    try:
        os.setns(ns, os.CLONE_NEWNET)
    finally:
        os.close(ns)


def _spawn(cmd: list[str], log: str) -> subprocess.Popen[bytes]:
    """A process that outlives this one, in a session of its own (a signal to the run's group is not for it)."""
    with open(folder() / log, "wb") as out:
        proc = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True, cwd="/",
                                env={"PATH": os.environ.get("PATH", "/usr/sbin:/usr/bin:/sbin:/bin"), "HOME": str(folder()),
                                     "LAB111_HOME": str(home())})
    return proc


def _start() -> None:
    here = folder()
    if len(str(here / "sock")) > 100:
        raise LabError(f"LAB111_HOME is too long for a socket: {home()}")
    if not Path("/etc/subuid").exists() or not Path("/etc/subgid").exists():
        raise LabError("this box has no /etc/subuid and /etc/subgid (empty files will do)")
    nobody = pwd.getpwnam("nobody")
    group = grp.getgrgid(nobody.pw_gid).gr_name
    (here / "subid").write_text("".join(f"{n}:{SHIFT}:{WIDTH}\n" for n in dict.fromkeys(("nobody", group))))
    (here / "daemon.json").write_text("{}\n")
    (here / "pid").unlink(missing_ok=True)
    proc = _spawn(["unshare", "--net", "--mount", "sh", "-c", START, "sh", str(here), f"nobody:{group}"], "log")
    use(f"unix://{here / 'sock'}")
    try:
        end = time.monotonic() + 60
        while docker("version", check=False).returncode:
            if proc.poll() is not None or time.monotonic() > end:
                raise LabError(f"the lab's docker daemon does not start: {(here / 'log').read_text()[-600:]}")
            time.sleep(0.2)
    except BaseException:  # half started it has no pid file yet, and nobody else would find it
        proc.terminate()  # unshare, sh and dockerd are one process, one after the other
        proc.wait(timeout=60)
        raise
    proc.returncode = 0
    if "name=userns" not in docker("info", "-f", "{{.SecurityOptions}}").stdout:
        stop()
        raise LabError("the lab's docker daemon does not map users: a machine's root would be the box's")
