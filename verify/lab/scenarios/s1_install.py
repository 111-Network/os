"""S1: the one command, on every distro the Layer 1 runbook names (V8)."""

from __future__ import annotations

import re
from collections.abc import Callable

from lab111 import release
from lab111.checks import Checks
from lab111.contract import BASELINE, ROOT_OWNED, SECRET, baseline
from lab111.images import DISTROS
from lab111.node import ONE_LINE, Node
from lab111.world import Channel, Machine, Network, World

TITLE = "install: the one command on Debian, Fedora and Arch; again; after a power cut; and gone again"
IMAGES = list(DISTROS)
MEMORY = 3.25

PLACES = "/etc /usr/local /usr/lib/systemd /usr/lib/udev /opt /srv /root /home /var /run /tmp"
NOT_OURS = re.compile("|".join((
    r"/var/(cache|log|tmp)/", r"/var/lib/(dpkg|apt|dnf|rpm|pacman|python|systemd|private)(/|$)", r".*/__pycache__(/|$)",
    r"/etc/(python3|alternatives|inputrc)(/|$)", r"/usr/local/lib/python3",
    r"/run/(systemd|log|user|sudo|dbus|lock|dnf|cryptsetup)(/|$)", r"/tmp/systemd-private-")))
"""Where the package manager, systemd and the scripts of the packages (python, readline) keep their own books. The packages
stay by design, and what a package owns is told apart by asking its manager. In here only a name with 111 in it is ours."""
OWNER = {"debian": "dpkg -S", "fedora": "rpm -qf", "arch": "pacman -Qo"}


def files(m: Machine) -> set[str]:
    """Every path in the places an installer may write to, on every filesystem mounted there."""
    return set(m.sh(f"find {PLACES}", timeout=60).stdout.splitlines())


def ours(path: str) -> bool:
    """Whether a new path can be the installer's or the node's (``lab111`` is the lab's own name, in the site mirror's)."""
    return not NOT_OURS.match(path) or "111" in path.rsplit("/", 1)[1].replace("lab111", "")


def unowned(m: Machine, paths: set[str]) -> list[str]:
    """Those of ``paths`` that belong to no package."""
    script = f'while read -r p; do {OWNER[m.distro]} "$p" >/dev/null 2>&1 || echo "$p"; done'
    return sorted(m.sh(script, stdin="\n".join(sorted(paths)) + "\n", timeout=60).stdout.split("\n")[:-1]) if paths else []


def kinds(m: Machine) -> list[str]:
    """The long-running programs, without their numbers and without what comes and goes on demand."""
    return sorted({args for _, _, _, args in m.processes() if "systemd-socket-proxyd" not in args
                   and "hostnamed" not in args and "timedated" not in args})


def owners(m: Machine, paths: dict[str, str]) -> dict[str, str]:
    """``user mode`` of paths below /var/lib/111, and ``link`` for the mode of a symbolic link, which has none."""
    script = 'for f; do if [ -L "$f" ]; then stat -c "%U link" "$f"; else stat -c "%U %a" "$f" || echo absent; fi; done'
    said = m.exec("sh", "-c", script, "sh", *(f"/var/lib/111/{rel}" for rel in paths.values())).stdout.splitlines()
    return dict(zip(paths, said, strict=True))


def roots_alone(is_: str) -> bool:
    """Whether ``owners`` says that nobody but root can write there."""
    user, _, mode = is_.partition(" ")
    return user == "root" and (mode == "link" or not int(mode, 8) & 0o022)


def payload_is_roots(c: Checks, m: Machine, version: str, when: str) -> None:
    """The security boundary of the on-disk layout: a hole in the daemon must not reach what root runs."""
    own = owners(m, {rel: rel.format(version=version) for rel in ROOT_OWNED})
    wrong = {rel: is_ for rel, is_ in own.items() if not roots_alone(is_)}
    c.that(not wrong, f"{when}: the payload, the receipt and the floor are root's, and only root can write them", wrong)


def healthy(c: Checks, n: Node, when: str) -> None:
    """The unit runs and the node says it is well."""
    def probe():
        got = n.m.exec("curl", "-s", "-o", "/dev/null", "-w", "%{http_code}", "http://127.0.0.1:11180/health").stdout
        return got == "200", {"health": got, "unit": n.m.exec("systemctl", "is-active", "111node").stdout.strip()}
    c.until(probe, f"{when}: /health answers 200", 90)
    c.equal(n.m.exec("systemctl", "is-active", "111node.service").stdout.strip(), "active", f"{when}: the unit is active")


def ports(m: Machine) -> set[tuple[str, str, int]]:
    """The open sockets, whoever holds them now."""
    return {s[:3] for s in m.listeners()}


def installed(c: Checks, n: Node, version: str, before: set[tuple[str, str, int]]) -> None:
    """What the person has after the one command."""
    m, base = n.m, baseline(BASELINE.read_text())
    healthy(c, n, "installed")
    status = n.get("/status")
    c.equal(status["node"]["version"], version, "it is the release of the channel")
    receipt = m.exec("cat", "/var/lib/111/receipt.json").stdout
    c.that('"degrade_branches": []' in receipt or '"degrade_branches"' not in receipt,
           "the receipt records no degraded branch", receipt[-600:])
    c.that(m.sh("find /var/lib/111/cache/packages -type f | grep -q .").returncode == 0,
           "the packages for an offline reinstall are kept")
    own = owners(m, {rel: rel for rel in SECRET})
    c.equal(own, {rel: f"node111 {mode}" for rel, mode in SECRET.items()}, "the identity is the node's alone (0700, 0600)")
    payload_is_roots(c, m, version, "installed")

    running = {name for name, match in base.processes.items() if any(match in p[3] for p in m.processes())}
    c.that({"rnsd", "111-agent"} <= running, "the transport and the agent run under the daemon", sorted(running))
    fresh = [s for s in m.listeners() if s[:3] not in before]
    tcp = [s for s in fresh if s[0] == "tcp"]
    wrong = [why for s in tcp if (why := base.unexpected(s[2], running, fabric=False))]
    c.that(tcp and not wrong, "only the documented ports are open", wrong or "none is open")
    c.that(set(base.required()) <= {s[2] for s in tcp}, "every port that is always open is open", tcp)
    c.that(all(s[1].startswith(("127.", "[::1]")) for s in tcp), "and only on loopback", tcp)
    udp = [s for s in fresh if s[0] == "udp" and s[3] != "rnsd"]  # mDNS is for LAN sharing (4-interface/README.md §3)
    c.that(not udp, "no UDP socket is open but the transport's own", udp)
    cap = re.findall(r"System Journal .* max ([0-9.]+[KMGT])", m.journal("-o", "cat"))
    c.that(cap and float(cap[-1][:-1]) <= 100 and cap[-1][-1] in "KM", "journald keeps the node's log under 100M",
           f"journald says max {cap[-1] if cap else 'nothing'}")


def helper(m: Machine) -> dict[str, str]:
    """What systemd says of the last run of the update helper."""
    said = m.exec("systemctl", "show", "-p", "Result,ExecMainStatus,ExecMainStartTimestampMonotonic", "111node-update.service")
    return dict(line.split("=", 1) for line in said.stdout.splitlines())


def one_distro(c: Checks, m: Machine, version: str) -> None:
    """The story on one machine: install, again, a power cut, uninstall."""
    n, name = Node(m), m.distro
    had_files, had_kinds, had_ports = files(m), kinds(m), ports(m)

    c.phase(f"{name}: the one command")
    got = n.install(version)
    c.need(got.returncode == 0, "curl … | sh ends well", got.stdout[-1500:] + got.stderr[-1500:])
    c.that("111 Network node installed." in got.stdout, "it says the node is installed", got.stdout[-800:])
    installed(c, n, version, had_ports)
    nid = n.id()

    c.phase(f"{name}: the same command again")
    state = "cd /var/lib/111 && sha256sum identity/keyset identity/mnemonic identity/nodeid && ls releases && " \
            "readlink current && cat /etc/systemd/system/111node* /etc/111/env /usr/local/bin/111-uninstall | sha256sum"
    was, pid = m.sh(state).stdout, m.exec("systemctl", "show", "-P", "MainPID", "111node").stdout
    got = n.install(version)
    c.that(got.returncode == 0, "it ends well", got.stdout[-1500:] + got.stderr[-1500:])
    c.equal(m.sh(state).stdout, was, "identity, release, units and settings are unchanged")
    healthy(c, n, "again")
    c.that(m.exec("systemctl", "show", "-P", "MainPID", "111node").stdout == pid, "the running daemon was left alone",
           m.journal("-n", "8"))
    payload_is_roots(c, m, version, "again")

    c.phase(f"{name}: a power cut")
    boot = m.boot_id()
    m.power_cut()
    said = m.power_on()
    c.that(m.boot_id() != boot, "control: this is another boot")
    c.equal(said, "running", "systemd comes up with no failed unit")
    healthy(c, n, "after the cut")
    n = Node(m)
    c.equal(n.id(), nid, "it is the same node")

    c.phase(f"{name}: the update helper runs")
    # systemd starts it whenever the daemon confirms its health in probation; here it finds nothing to do.
    before = helper(m)
    got = m.exec("systemctl", "start", "111node-update.service")
    after = helper(m)
    c.need(got.returncode == 0 and after["ExecMainStatus"] == "0" and after["Result"] == "success"
           and after["ExecMainStartTimestampMonotonic"] not in ("0", before["ExecMainStartTimestampMonotonic"]),
           "it ran, and ended well", [got.stderr, before, after])
    answer = n.api("PATCH", "/fabric/settings", {"custody_opt_in": True})
    saved = '"custody_opt_in": true' in m.exec("cat", "/var/lib/111/fabric/settings").stdout
    c.that(saved, "the running daemon can still save a setting afterwards",
           [m.exec("stat", "-c", "%n %U %a", "/var/lib/111", "/var/lib/111/fabric").stdout, m.journal("-n", "3", "-o", "cat")])
    c.that(saved or answer.status >= 400, "and it does not say saved when it was not", answer)

    c.phase(f"{name}: 111-uninstall")
    got = m.exec("sudo", "/usr/local/bin/111-uninstall", user="lab", timeout=120)
    c.that(got.returncode == 0, "it ends well", got.stdout + got.stderr)
    c.equal(m.exec("getent", "passwd", "node111").stdout, "", "the node's user is gone")
    units = m.exec("systemctl", "list-units", "--all", "--no-legend", "--plain", "111node*", "*111node*").stdout
    c.equal(units.strip(), "", "no unit of it is loaded")
    c.equal([p for p in kinds(m) if p not in had_kinds], [], "no process of it runs")
    c.equal(sorted(ports(m) - had_ports), [], "no port of it is open")
    left = unowned(m, {p for p in files(m) - had_files if ours(p)})
    logs = [p for p in left if "/log/journal/" in p]
    c.equal([p for p in left if p not in logs], [], "no file of it is left")
    c.equal(logs, [], "nor its journal")


def private_umask(c: Checks, m: Machine) -> None:
    """A person whose new files are nobody else's business (``umask 077``, the default on a hardened machine)."""
    n = Node(m)
    c.phase("debian: umask 077")
    got = n.install(line=f"umask 077; {ONE_LINE}")
    c.that(got.returncode == 0, "the one command ends well", got.stdout[-600:] + got.stderr[-600:] + m.journal("-n", "3"))
    c.equal(m.exec("systemctl", "is-active", "111node.service").stdout.strip(), "active", "the unit is active")


def no_sudo(c: Checks, m: Machine) -> None:
    """The runbook's step 7: a machine with a root account and no sudo."""
    n, version = Node(m), release.load()["current"]
    c.phase("debian: no sudo on the machine")
    m.sh("mv /usr/bin/sudo /usr/bin/sudo.away", check=True)
    got = n.install(version)
    line = next((ln.strip() for ln in got.stdout.splitlines() if ln.strip().startswith("su -c ")), "")
    c.need(got.returncode == 1 and line, "it stops and prints the line for root", got.stdout + got.stderr)
    env = " ".join(f"{k}='{v}'" for k, v in n.overrides(version).items())
    got = m.sh(f"export {env}; {line}", timeout=600)  # typed by root, as printed
    c.that(got.returncode == 0, "that line, typed by root, installs", got.stdout[-1500:] + got.stderr[-1500:])
    healthy(c, n, "without sudo")


def older_shim(c: Checks, m: Machine, channel: Channel) -> None:
    """The runbook's step 5: yesterday's pinned shim on a machine that has moved on."""
    n, now = Node(m), release.load()
    older, newer = now["current"], now["next"]
    c.phase("debian: an older shim")

    def current() -> str:
        return m.exec("readlink", "/var/lib/111/current").stdout.strip()

    pinned = f"curl -fsSL http://install.111.network/v{older}/install.sh | sh"
    got = n.install(older, line=pinned)
    c.control(got.returncode == 0 and current().endswith(older), "the older shim installs on a machine that has nothing",
              got.stdout[-800:] + got.stderr[-800:])
    channel.publish(newer)
    got = n.install(newer)
    c.need(got.returncode == 0 and current().endswith(newer), "the next release installs over it",
           got.stdout[-1500:] + got.stderr[-1500:])
    healthy(c, n, "the next release")
    c.equal(n.get("/status")["node"]["version"], newer, "the node runs the release the installer says it installed")
    channel.publish(older)  # a mirror that lags, or a channel turned back: the shim and its manifest are both the older
    got = n.install(older, line=pinned)
    said = got.stdout + got.stderr
    refusal = next((x for x in said.splitlines() if "refusing downgrade" in x), "")
    c.that(got.returncode != 0 and newer in refusal and older in refusal,
           "the older shim now refuses, and says that it would be a downgrade", said[-800:])
    c.that(current().endswith(newer), "the newer release is still in place", current())
    healthy(c, n, "after the refusal")


def run(w: World, c: Checks) -> None:
    """Every distro, and the variants, each on a machine that has never seen 111; all at once."""
    lan, moving, version = w.lan("lan-a"), w.lan("lan-b"), release.load()["current"]
    w.channel([lan])
    other = w.channel([moving], name="channel-b")  # the one that moves on while the others install

    def on(name: str, distro: str, net: Network, story: Callable[[Checks, Machine], None]) -> Callable[[Checks], None]:
        def told(c: Checks) -> None:
            m = w.machine(name, distro, [net])
            story(c, m)
            if not c.failed:  # else its journals are evidence
                m.power_cut()  # its memory and its share of the CPUs are the others'
        return told

    c.beside({d: on(d, d, lan, lambda c, m: one_distro(c, m, version)) for d in DISTROS}
             | {"umask": on("umask", "debian", lan, private_umask), "no-sudo": on("no-sudo", "debian", lan, no_sudo),
                "older": on("older", "debian", moving, lambda c, m: older_shim(c, m, other))})
