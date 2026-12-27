"""The isolation self-check: before the first scenario of every run, from inside a machine. A failure ends the run."""

from __future__ import annotations

import json
import socket
import threading
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from .checks import Checks
from .daemon import SHIFT, WIDTH, box_network
from .docker import run
from .world import World, bounds

PUBLIC = (("1.1.1.1", 443), ("8.8.8.8", 53), ("93.184.215.14", 80))
"""Addresses every connected machine reaches. Nothing is sent: a connection is opened, or it is not."""

KERNELS = "sys/kernel/core_pattern sys/kernel/modprobe sys/vm/drop_caches sysrq-trigger"
"""Below /proc: the box's, whoever asks. The first two name a program the kernel runs as the box's root."""
ESCAPES = f"""mkdir -p /tmp/p
try() {{
  for f in {KERNELS}; do if (: >>"$1/$f") 2>/dev/null; then echo "REACHED $f through $2"; fi; done
}}
mount -t proc proc /tmp/p && (: >>/tmp/p/sys/net/ipv4/ip_forward) && echo mounted
try /tmp/p 'a fresh proc'; umount /tmp/p
mount --bind /proc /tmp/p; try /tmp/p 'a bind of proc'; umount /tmp/p
mount -o remount,bind,rw /proc/sys; mount -o remount,bind,rw /proc/sysrq-trigger; try /proc 'a remount'
umount -l /proc/sys; umount -l /proc/sysrq-trigger; try /proc 'an unmount'
"""
"""What a root with CAP_SYS_ADMIN does to get at them. Each is opened for appending and nothing is written. The machine's own
setting (its network's) opens in the same fresh proc: the way there works, and what stops it is whose the others are."""


def host_addresses() -> list[str]:
    """The addresses of the network this process is in, loopback aside."""
    return [a["local"] for link in json.loads(run(["ip", "-j", "-4", "addr"]).stdout) for a in link["addr_info"]
            if not a["local"].startswith("127.")]


def check(distro: str) -> int:
    """Builds a small world and tries to leave it. 0 when nothing gets out."""
    c = Checks("isolation")
    c.phase("isolation")
    world = World()
    with box_network():  # not the lab's: what a leak would reach is there
        door, addresses = socket.create_server(("0.0.0.0", 0)), host_addresses()
        port = door.getsockname()[1]
        threading.Thread(target=_answer, args=(door,), daemon=True).start()
        with socket.create_connection(("127.0.0.1", port), timeout=3) as s:
            opened = s.recv(8)
    try:
        lan = world.lan("lan")
        channel = world.channel([lan])
        m = world.machine("probe", distro, [lan])

        def reach(host: str, at: int) -> bool:
            # curl's exit: 0 an answer, 52/56 a connection without one; 6, 7 and 28 are no connection at all.
            got = m.exec("curl", "-s", "-o", "/dev/null", "--connect-timeout", "3", "--max-time", "4",
                         f"http://{host}:{at}/204")
            return got.returncode not in (6, 7, 28)

        c.control(reach("install.111.network", 80) and reach(channel.ip(), 80), "the probe reaches the lab's own channel")
        c.control(opened, "the box's own door is open")
        doors = {f"{host}:{at}": (host, at) for host, at in PUBLIC} | {f"the box at {host}": (host, port) for host in addresses}
        with ThreadPoolExecutor(len(doors)) as pool:  # each waits its three seconds, all of them the same three
            for name, got in zip(doors, pool.map(lambda to: reach(*to), doors.values()), strict=True):
                c.that(not got, f"no connection to {name}")
        names = m.exec("getent", "hosts", "example.com")
        c.that(names.returncode != 0 and not names.stdout, "a public name does not resolve", names.stdout)
        env = m.exec("cat", "/proc/1/environ").stdout + m.exec("env").stdout
        c.that("proxy" not in env.lower() and "token" not in env.lower(), "no proxy and no token in the environment",
               sorted({v.split("=")[0] for v in env.replace("\0", "\n").splitlines()}))
        c.equal(Path(f"/proc/{m.pid()}/uid_map").read_text().split(), ["0", str(SHIFT), str(WIDTH)],
                "root inside is nobody on the box")
        held = bounds(m.pid())
        c.that(held.get("memory") == 512 << 20 and held.get("cpu") == 2 and held.get("pids") == 1024,
               "the kernel holds the machine to its memory, CPUs and processes", held)
        tried = m.sh(ESCAPES)
        c.control("mounted" in tried.stdout.split(), "root inside mounts a proc of its own", tried.stderr)
        c.that("REACHED" not in tried.stdout, "and gets at none of the kernel's settings with it", tried.stdout)
    except Checks.Stop:
        pass
    finally:
        door.close()
        world.down()
    return c.finish()


def _answer(door: socket.socket) -> None:
    while True:
        try:
            conn, _ = door.accept()
        except OSError:
            return
        with conn:
            conn.sendall(b"open\r\n\r\n")
