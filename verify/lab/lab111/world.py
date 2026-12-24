"""Machines, networks and the channel of one run. Everything carries ``111lab=<run>`` and ``down`` goes by that label.

A machine is a container in the lab's own docker (daemon.py: its root is nobody on the box, its networks have no uplink). It
boots systemd as PID 1 with the few capabilities it needs, on networks docker made ``--internal`` and whose bridge has no
address of its own. ``audit`` states the isolation rules a container must meet and is asked for every one before it starts."""

from __future__ import annotations

import contextlib
import fcntl
import ipaddress
import itertools
import json
import os
import re
import secrets
import subprocess
import sys
import time
from collections.abc import Iterable
from pathlib import Path
from typing import Any

from . import daemon, images, release
from .docker import LABEL, LabError, docker, home, ids, inspect, ours, run
from .links import Links, in_netns

LANS = [ipaddress.IPv4Network(f"10.111.{n}.0/24") for n in range(1, 255)]
"""Private ranges for a site's LAN (10.111.0.0/24 is the network-namespace gates')."""
WANS = [*ipaddress.IPv4Network("198.51.100.0/24").subnets(new_prefix=27),
        *ipaddress.IPv4Network("192.0.2.0/24").subnets(new_prefix=27)]
"""Documentation ranges for the WAN: no private address, so the nodes treat it as the internet it plays."""
CAPS = ("AUDIT_WRITE", "CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "KILL", "NET_ADMIN", "NET_BIND_SERVICE", "NET_RAW",
        "SETFCAP", "SETGID", "SETPCAP", "SETUID", "SYS_ADMIN", "SYS_CHROOT")
"""What systemd and a sandboxed unit need, each good for the machine's own namespaces only. SYS_ADMIN is for mounts and
namespaces. Never SYS_TIME: the clock is the box's."""
ENV_OK = {"PATH", "HOME", "HOSTNAME", "LANG", "container", "LAB111_ROUTER", "LAB111_AS"}
LOGIN = 'umask 022; exec "$@"'


def pick(pool: Iterable[ipaddress.IPv4Network], used: Iterable[ipaddress.IPv4Network]) -> ipaddress.IPv4Network:
    """The first range of ``pool`` that overlaps nothing in use."""
    taken = list(used)
    for net in pool:
        if not any(net.overlaps(u) for u in taken):
            return net
    raise LabError("no free address range for a lab network (old worlds? lab.py down --all)")


def used_ranges() -> list[ipaddress.IPv4Network]:
    """The ranges the box and docker already use."""
    out = []
    for route in json.loads(run(["ip", "-j", "-4", "route"]).stdout):
        if route.get("dst", "default") != "default":
            out.append(ipaddress.IPv4Network(route["dst"], strict=False))
    for net in inspect("network", *docker("network", "ls", "-q", "--no-trunc").stdout.split()):
        for conf in net["IPAM"].get("Config") or []:
            if ":" not in conf.get("Subnet", ":"):
                out.append(ipaddress.IPv4Network(conf["Subnet"]))
    return out


def cgroup_root() -> Path:
    """The box's cgroup2 tree: systemd in a machine gets a directory of its own in it, nothing else of it."""
    for line in Path("/proc/mounts").read_text().splitlines():
        kind = line.split()
        if kind[2] == "cgroup2":
            return Path(kind[1])
    raise LabError("no cgroup2 mount on this box: systemd cannot boot in a container here")


def own_cgroup(source: str) -> bool:
    """Whether a host path is a machine's directory in the cgroup tree: the one thing a machine may write."""
    return re.fullmatch(r"/sys/fs/cgroup(/unified)?/lab111/[\w.-]+", source) is not None


def bounds(pid: int, root: Path = Path("/")) -> dict[str, float]:
    """What the kernel holds a process to, whatever docker says it asked for: ``memory`` (bytes), ``pids`` and ``cpu`` (CPUs),
    each the tightest of the process's cgroup and those above it. A name that is missing has no limit."""
    where: dict[str, str] = {}
    for line in (root / f"proc/{pid}/cgroup").read_text().splitlines():
        _, controllers, path = line.split(":", 2)
        where |= {name: path for name in controllers.split(",")}  # "" is the one tree of cgroup v2
    out: dict[str, float] = {}
    for line in (root / "proc/mounts").read_text().splitlines():
        _, mount, kind, options = line.split()[:4]
        names = {"cgroup2": [""], "cgroup": options.split(",")}.get(kind, [])
        for path in {where[n] for n in names if n in where}:
            top = root / mount.lstrip("/")
            at = top / path.lstrip("/")
            for d in (at, *at.parents):
                for name, limit in _limits(d).items():
                    out[name] = min(limit, out.get(name, limit))
                if d == top:
                    break
    return out


def _limits(d: Path) -> dict[str, float]:
    """The limits written in one cgroup directory, v1's files or v2's."""
    def words(name: str) -> list[str]:
        f = d / name
        return f.read_text().split() if f.is_file() else []
    out: dict[str, float] = {}
    for name, files in (("memory", ("memory.max", "memory.limit_in_bytes")), ("pids", ("pids.max",))):
        for got in (words(f)[:1] for f in files):
            if got and got != ["max"] and int(got[0]) < 1 << 60:  # v1 writes "no limit" as a number near 2^63
                out[name] = int(got[0])
    quota = words("cpu.max") or [*words("cpu.cfs_quota_us"), *words("cpu.cfs_period_us")]
    if len(quota) == 2 and quota[0] not in ("max", "-1"):
        out["cpu"] = int(quota[0]) / int(quota[1])
    return out


def audit(box: dict[str, Any], networks: dict[str, bool], image_env: Iterable[str] = ()) -> list[str]:
    """What a container (``docker inspect``) breaks of the isolation rules; empty when nothing. ``networks`` says of each
    network's name whether docker made it internal; ``image_env`` is what the image itself sets."""
    host, bad = box["HostConfig"], []
    if host.get("Privileged"):
        bad.append("privileged")
    if set(host.get("CapAdd") or []) - {f"CAP_{c}" for c in CAPS} - set(CAPS):
        bad.append(f"capabilities {host['CapAdd']}")
    if [c.upper() for c in host.get("CapDrop") or []] != ["ALL"]:
        bad.append("does not drop every capability first")
    if host.get("PortBindings") or host.get("PublishAllPorts"):
        bad.append("publishes a port on the host")
    if not host.get("Memory") or not host.get("PidsLimit") or not host.get("NanoCpus"):
        bad.append("has no memory, pid or CPU limit")
    for space in ("NetworkMode", "PidMode", "IpcMode", "UTSMode", "UsernsMode"):
        if host.get(space) == "host":
            bad.append(f"shares the host's {space}")
    if host.get("Devices") or host.get("DeviceCgroupRules"):
        bad.append("has a device of the host's")
    for mount in box.get("Mounts", []):
        source = mount.get("Source", "")
        if mount.get("Type") == "bind" and source.endswith("docker.sock"):
            bad.append("has the docker socket")
        elif mount.get("Type") == "bind" and mount.get("RW") and not own_cgroup(source):
            bad.append(f"can write the host's {source}")
    for name in box.get("NetworkSettings", {}).get("Networks") or {}:
        if not networks.get(name):
            bad.append(f"is on {name}, which is not internal")
    loose = {e.split("=", 1)[0] for e in set(box["Config"].get("Env") or []) - set(image_env)} - ENV_OK
    if loose:
        bad.append(f"carries variables {sorted(loose)}")
    return bad


class Network:
    """One bridge: a LAN or the WAN."""

    def __init__(self, name: str, full: str, subnet: ipaddress.IPv4Network, bridge: str) -> None:
        self.name, self.full, self.subnet, self.bridge = name, full, subnet, bridge
        self.free = itertools.count(10)

    @property
    def router(self) -> str:
        """``.1``: the channel where it is on this network, else nobody. Nothing forwards there: there is no uplink."""
        return str(self.subnet.network_address + 1)

    def address(self) -> str:
        """The next free address."""
        return str(self.subnet.network_address + next(self.free))


class Container:
    """What a machine and a companion server share."""

    def __init__(self, world: World, name: str, nets: list[Network], addresses: dict[str, str]) -> None:
        self.world, self.name, self.nets, self.addresses = world, name, nets, addresses
        self.container = f"111lab-{world.run}-{name}"
        self.memory = 0

    def __repr__(self) -> str:
        return self.name

    def ip(self, net: Network | None = None) -> str:
        """Its address on a network (the first when none is named)."""
        return self.addresses[(net or self.nets[0]).name]

    def _state(self, field: str) -> str:
        return docker("container", "inspect", "-f", f"{{{{.State.{field}}}}}", self.container).stdout.strip()

    def running(self) -> bool:
        """Powered on."""
        return self._state("Running") == "true"

    def pid(self) -> int:
        """Its first process, as the host counts."""
        pid = int(self._state("Pid"))
        if not pid:
            raise LabError(f"{self.name} is off")
        return pid

    def exec(self, *argv: str, user: str = "root", stdin: str | bytes | None = None, timeout: float = 60,
             check: bool = False, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        """A command inside, as root or as the machine's person (``lab``)."""
        where = ["-u", user, "-w", "/root" if user == "root" else f"/home/{user}"] if user != "" else []
        given = {"HOME": "/root" if user == "root" else f"/home/{user}"} | (env or {}) if user != "" else env or {}
        flags = [f for k, v in given.items() for f in ("-e", f"{k}={v}")]
        return docker("exec", *(["-i"] if stdin is not None else []), *where, *flags, self.container, *argv, stdin=stdin,
                      timeout=timeout, check=check)

    def sh(self, script: str, **kw: Any) -> subprocess.CompletedProcess[str]:
        """``exec`` of a line of shell."""
        return self.exec("sh", "-c", script, **kw)

    def power_cut(self) -> None:
        """Every process gone at once, the disk kept: no unmount, no shutdown, no last word."""
        docker("kill", self.container)

    def log(self) -> str:
        """What its first process printed."""
        got = docker("logs", self.container)
        return got.stdout + got.stderr


class Machine(Container):
    """A Linux machine under systemd."""

    distro = ""
    limits: dict[str, Any] = {}

    def exec(self, *argv: str, **kw: Any) -> subprocess.CompletedProcess[str]:
        """``Container.exec`` with the umask a login gives (docker's is whatever its daemon was started with)."""
        return super().exec("sh", "-c", LOGIN, "sh", *argv, **kw)

    def cgroup(self) -> Path:
        """Its directory in the box's cgroup2 tree."""
        return cgroup_root() / "lab111" / self.container

    def fresh_cgroup(self) -> None:
        """An empty one: a power cut leaves the old tree, and systemd expects none. The machine's root gets what systemd
        needs of it (kernel cgroup-v2.rst, "Delegation") and not the limits: docker sets those on the cgroup it made, which
        holds where the controllers are v1's; on a box with v2 alone they are written here."""
        root, mine = cgroup_root(), self.cgroup()
        drop_cgroup(mine)
        mine.mkdir(parents=True)
        if "memory" in (root / "cgroup.controllers").read_text().split():
            for d in (root, mine.parent):
                (d / "cgroup.subtree_control").write_text("+cpu +memory +pids")
            for name, value in self.limits.items():
                (mine / name).write_text(str(value))
        for name in ("", "cgroup.procs", "cgroup.subtree_control", "cgroup.threads"):
            os.chown(mine / name, daemon.SHIFT, daemon.SHIFT)

    def power_on(self, wait: bool = True) -> str:
        """Boots it (a new boot_id, images/node/boot) and waits for systemd. Returns what systemd says of itself. Its links are
        in the state they were left in before anything in it runs."""
        self.fresh_cgroup()
        docker("start", self.container, timeout=120)
        self.world.links.apply(self)
        (self.cgroup() / "cgroup.procs").write_text(str(self.pid()))
        return self.booted() if wait else ""

    def shut_down(self) -> None:
        """An orderly ``poweroff``."""
        docker("stop", "-t", "90", self.container, timeout=120)

    def booted(self, deadline: float = 90) -> str:
        """Waits until systemd has finished booting: ``running``, or ``degraded`` with the units that failed."""
        end, state = time.monotonic() + deadline, ""
        while time.monotonic() < end:
            state = self.exec("systemctl", "is-system-running").stdout.strip()
            if state == "running":
                return state
            if state == "degraded":
                failed = self.exec("systemctl", "--failed", "--no-legend", "--plain").stdout
                return f"degraded: {' '.join(line.split()[0] for line in failed.splitlines() if line.strip())}"
            time.sleep(0.3)
        raise LabError(f"{self.name} did not boot in {deadline:.0f} s (systemd says {state or 'nothing'}): "
                       f"{self.log()[-400:]}")

    def boot_id(self) -> str:
        """The kernel's name for this boot."""
        return self.read("/proc/sys/kernel/random/boot_id").strip()

    def read(self, path: str) -> str:
        """A file's text."""
        return self.exec("cat", path, check=True).stdout

    def write(self, path: str, data: str | bytes, mode: str = "0644", owner: str = "root:root") -> None:
        """A file, whole, with its mode and owner."""
        self.exec("sh", "-c", 'umask 077; cat >"$1.lab" && chown "$3" "$1.lab" && chmod "$2" "$1.lab" && mv "$1.lab" "$1"',
                  "sh", path, mode, owner, stdin=data, check=True)

    def journal(self, *args: str) -> str:
        """The daemon's journal (it has its own namespace), with journalctl's arguments."""
        return self.exec("journalctl", "--namespace=111node", "--no-pager", "-o", "short-iso", *args).stdout

    def listeners(self) -> list[tuple[str, str, int, str]]:
        """Every listening socket: ``(tcp|udp, address, port, process)``, read from the host (nothing inside helps)."""
        out = []
        for line in in_netns(self.pid(), "ss", "-H", "-tulnp").splitlines():
            f = line.split()
            address, port = f[4].rsplit(":", 1)
            who = f[6].split('"')[1] if len(f) > 6 and '"' in f[6] else ""
            if not address.startswith("127.0.0.11"):  # docker's own name server
                out.append((f[0], address, int(port), who))
        return sorted(set(out))

    def processes(self) -> list[tuple[int, int, str, str]]:
        """``(pid, parent, user, command line)`` of every process inside (its own numbering)."""
        out = []
        for line in self.exec("ps", "-eo", "pid=,ppid=,user=,args=").stdout.splitlines():
            pid, ppid, user, args = line.split(None, 3)
            if not args.startswith("ps -eo"):
                out.append((int(pid), int(ppid), user, args))
        return out


class Channel(Container):
    """install.111.network and the site mirror (images/channel/server.py)."""

    def publish(self, version: str) -> None:
        """Makes a release the stable one, from the next request on."""
        self.exec("sh", "-c", 'echo "$1" >/run/lab111/new && mv /run/lab111/new /run/lab111/stable', "sh", version,
                  user="", check=True)


class World:
    """The machines and networks of one run. ``memory``: how many GB they may have together (0: nobody counts)."""

    def __init__(self, memory: float = 0) -> None:
        if not ours():
            raise LabError("a world is built in the lab's own docker only (lab111/daemon.py)")
        self.memory, self.over = memory, False
        self.run = f"r{secrets.token_hex(3)}"
        ledger(self.run).write_text("")
        self.label = f"{LABEL}={self.run}"
        self.nets: dict[str, Network] = {}
        self.boxes: dict[str, Container] = {}
        self.links = Links(f"lab111_{self.run}")

    def keep(self) -> None:
        """It stays when the process that built it ends (``lab.py down`` removes it)."""
        ledger(self.run).write_text(KEPT)

    # -- building ------------------------------------------------------------------------------------------------

    def lan(self, name: str) -> Network:
        """A site's LAN."""
        return self._network(name, LANS)

    def wan(self, name: str = "wan") -> Network:
        """The network between sites. It is as isolated as a LAN: the internet it plays is the channel and companions."""
        return self._network(name, WANS)

    def _network(self, name: str, pool: list[ipaddress.IPv4Network]) -> Network:
        with open(daemon.folder() / "ranges", "a", encoding="utf-8") as one_at_a_time:  # another run looks for a range too
            fcntl.flock(one_at_a_time, fcntl.LOCK_EX)
            subnet = pick(pool, used_ranges())
            net = Network(name, f"111lab-{self.run}-{name}", subnet, f"l{self.run[:10]}-{len(self.nets)}")
            docker("network", "create", "--internal", "--subnet", str(subnet), "--label", self.label, "--label",
                   f"{LABEL}.net={name}", "-o", "com.docker.network.bridge.gateway_mode_ipv4=isolated", "-o",
                   f"com.docker.network.bridge.name={net.bridge}", net.full)
        # Docker's rule for an internal network drops what is not addressed to its subnet, multicast and broadcast
        # included; a real LAN carries both (mDNS). From this bridge to this bridge only: no way out is opened.
        run(["iptables", "-w", "-I", "DOCKER-USER", "-i", net.bridge, "-o", net.bridge, "-m", "comment", "--comment",
             self.label, "-j", "ACCEPT"])
        self.nets[name] = net
        return net

    def _create(self, box: Container, image: str, flags: list[str], cmd: list[str], aliases: Iterable[str],
                memory: str, cpus: float, pids: int) -> None:
        if self.over:
            raise LabError(f"no {box.name}: the world is gone")
        nets = []
        for net in box.nets:
            nets += ["--network", ",".join([f"name={net.full}", f"ip={box.addresses[net.name]}",
                                            *(f"alias={a}" for a in (box.name, *aliases))])]
        docker("create", "--name", box.container, "--hostname", box.name, "--label", self.label, "--label",
               f"{LABEL}.machine={box.name}", "--memory", memory, "--memory-swap", memory, "--cpus", str(cpus),
               "--pids-limit", str(pids), "--cap-drop", "ALL", "--sysctl", "net.ipv4.ip_forward=0", "--log-opt",
               "max-size=10m", "--pull", "never", *nets, *flags, image, *cmd)
        self.boxes[box.name] = box
        internal = {n["Name"]: bool(n["Internal"]) for n in inspect("network", *(n.full for n in box.nets))}
        made = inspect("container", box.container)[0]
        bad = audit(made, internal, inspect("image", made["Image"])[0]["Config"].get("Env") or [])
        if bad:  # it never starts; down() removes it
            raise LabError(f"{box.name} is not isolated: {'; '.join(bad)}")
        host = made["HostConfig"]
        box.memory = host["Memory"]
        if self.memory and sum(b.memory for b in list(self.boxes.values())) > self.memory * (1 << 30):
            raise LabError(f"with {box.name} this world has more memory than its scenario's MEMORY says ({self.memory} GB)")
        if isinstance(box, Machine):
            box.limits = {"memory.max": host["Memory"], "memory.swap.max": 0, "pids.max": host["PidsLimit"],
                          "cpu.max": f"{host['NanoCpus'] // 10_000} 100000"}

    def machine(self, name: str, distro: str, nets: list[Network], *, memory: str = "512m", cpus: float = 2,
                pids: int = 1024, plays: str = "metal", boot: bool = True) -> Machine:
        """A machine of this distro, booted, with the memory of the smallest Raspberry Pi 111 is for. ``plays="container"``
        leaves the installer the truth (images/node/boot)."""
        if images.missing([distro]):
            raise LabError(f"no image for {distro}: run lab.py images")
        box = Machine(self, name, nets, {n.name: n.address() for n in nets})
        box.distro = distro
        flags = [f for cap in CAPS for f in ("--cap-add", cap)]
        flags += ["--tmpfs", "/run:mode=755", "--tmpfs", "/run/lock:mode=1777", "-e", "container=docker", "-e",
                  f"LAB111_ROUTER={nets[0].router}", "-e", f"LAB111_AS={plays}", "--label", f"{LABEL}.distro={distro}",
                  "-v", f"{box.cgroup()}:/sys/fs/cgroup:rw"]
        if distro != "debian":  # Debian keeps /tmp on the disk, the others in memory
            flags += ["--tmpfs", "/tmp:exec,mode=1777"]
        if "apparmor" in docker("info", "-f", "{{.SecurityOptions}}").stdout:
            flags += ["--security-opt", "apparmor=unconfined"]  # its default profile forbids systemd's mounts
        box.fresh_cgroup()
        self._create(box, images.tag(distro), flags, [], [], memory, cpus, pids)
        self.links.machines[name] = box
        if boot:
            box.power_on()
            if distro == "arch":  # pacstrap leaves the package database behind; the image cannot (the mirror is the lab's)
                box.exec("pacman", "-Sy", "--noconfirm")
        return box

    def companion(self, name: str, image: str, nets: list[Network], cmd: Iterable[str] = (), *, flags: Iterable[str] = (),
                  aliases: Iterable[str] = (), memory: str = "256m", cpus: float = 1, pids: int = 256,
                  kind: type[Container] = Container, addresses: dict[str, str] | None = None) -> Any:
        """A server without systemd: no root filesystem to write, no capability, no way to gain one. ``image`` is a name of
        images/pins.toml."""
        box = kind(self, name, nets, addresses or {n.name: n.address() for n in nets})
        self._create(box, images.tag(image), ["--read-only", "--security-opt", "no-new-privileges", *flags], list(cmd), aliases,
                     memory, cpus, pids)
        docker("start", box.container)
        return box

    def channel(self, nets: list[Network], stable: str = "", name: str = "channel") -> Channel:
        """install.111.network on these networks, at each one's ``.1``, with ``stable`` (the release under test) published."""
        if images.missing(["channel"]):
            raise LabError("no channel image: run lab.py images")
        box = self.companion(name, "channel", nets, kind=Channel, memory="128m",
                             aliases=("install.111.network", "mirror.lab111"),
                             flags=["--tmpfs", "/run/lab111:mode=1777,size=1m", "-v",
                                    f"{home() / 'releases'}:/srv/releases:ro"],
                             addresses={n.name: n.router for n in nets})
        box.publish(stable or release.load()["current"])
        return box

    # -- the end -------------------------------------------------------------------------------------------------

    def down(self) -> None:
        """Removes what carries this run's label. A thread that still builds in it is refused."""
        self.over = True
        remove(self.run)


KEPT = "kept\n"


def ledger(name: str) -> Path:
    """The lab's own word that a run exists: written before its first network, gone after its last trace."""
    return daemon.folder() / "runs" / name


def kept(name: str = "") -> bool:
    """Whether this world is to stay when nobody uses it (without a name: whether any is)."""
    found = [ledger(name)] if name else list(ledger("").iterdir())
    return any(f.is_file() and f.read_text() == KEPT for f in found)


def tidy() -> None:
    """Removes the runs nobody kept: called while no process that owns one is there (daemon.py). What does not go is said and
    stays in the ledger; it stops nobody else."""
    for name in runs():
        if not kept(name):
            try:
                remove(name)
            except LabError as e:
                print(f"note: {e}", file=sys.stderr, flush=True)
    with contextlib.suppress(OSError):  # not there, or a kept world's machines are in it
        os.rmdir(cgroup_root() / "lab111")


def runs() -> list[str]:
    """Every run something is left of, whatever it is: a line in the ledger, a labelled container, network or volume, a
    firewall line, a table."""
    out = {f.name for f in ledger("").iterdir()}
    for kind in (["ps", "-a"], ["network", "ls"], ["volume", "ls"]):
        out |= set(docker(*kind, "--filter", f"label={LABEL}", "--format", f'{{{{.Label "{LABEL}"}}}}').stdout.split())
    out |= set(re.findall(rf'"?{LABEL}=(\w+)"?', chain()))
    out |= set(re.findall(r"^table bridge lab111_(\w+)$", run(["nft", "list", "tables", "bridge"], check=False).stdout, re.M))
    return sorted(out)


def drop_cgroup(path: Path) -> None:
    """Removes a cgroup directory with everything below it (a cgroup goes by rmdir, children first)."""
    end = time.monotonic() + 10
    while path.is_dir():
        for sub, _, _ in os.walk(path, topdown=False):
            try:
                os.rmdir(sub)
            except OSError:  # a dying process still in it
                if time.monotonic() > end:
                    raise
        if path.is_dir():
            time.sleep(0.1)


def remove(name: str) -> list[str]:
    """Removes every container, network, volume, firewall line, table and cgroup of a run, and says what it was. Each on its
    own: what does not go keeps nothing else here, and is reported at the end; the run then stays in the ledger."""
    label, gone, bad = f"{LABEL}={name}", [], []

    def step(what: str, *cmd: str | Path) -> None:
        try:
            drop_cgroup(cmd[0]) if isinstance(cmd[0], Path) else run([str(c) for c in cmd])
            gone.append(what)
        except (LabError, OSError) as e:
            bad.append(f"{what}: {e}")

    boxes = ids("container", label)
    if boxes:
        step(f"{len(boxes)} container(s) of {name}", "docker", "rm", "-f", "-v", *boxes)
    for d in sorted((cgroup_root() / "lab111").glob(f"111lab-{name}-*")):  # the name of the container it was made for
        step(f"cgroup {d.name}", d)
    for kind in ("network", "volume"):
        things = ids(kind, label)
        if things:  # docker goes on past the one that does not go
            step(f"{len(things)} {kind}(s) of {name}", "docker", kind, "rm", *things)
    for line in firewall_lines(chain(), name):
        step(f"firewall line of {line[2]}", "iptables", "-w", "-D", *line)
    if f"table bridge lab111_{name}\n" in run(["nft", "list", "tables", "bridge"], check=False).stdout:
        step(f"table lab111_{name}", "nft", "delete", "table", "bridge", f"lab111_{name}")
    if bad:
        raise LabError(f"{name} is not all gone: {'; '.join(bad)}")
    ledger(name).unlink(missing_ok=True)
    return gone


def chain() -> str:
    """Docker's chain for the user's own rules, where the lab's lines are."""
    return run(["iptables", "-w", "-S", "DOCKER-USER"], check=False).stdout


def firewall_lines(text: str, name: str) -> list[list[str]]:
    """The run's lines in docker's user chain (``iptables -S``), as arguments of ``iptables -D``: found by their comment,
    the lab's label, whole."""
    lines = [[w.strip('"') for w in line.split()] for line in text.splitlines()]
    return [words[1:] for words in lines if words[:1] == ["-A"] and f"{LABEL}={name}" in words]
