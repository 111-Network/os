#!/usr/bin/env python3
"""The lab: real 111 nodes, installed by the one command on real distros, on a network with no way out (README.md)."""

from __future__ import annotations

import argparse
import importlib.util
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from types import ModuleType
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from lab111 import daemon, images, isolation, release, world  # noqa: E402
from lab111.checks import Checks  # noqa: E402
from lab111.docker import LABEL, LabError, clean_env, home, ids, inspect  # noqa: E402
from lab111.node import Node  # noqa: E402

SCENARIOS = Path(__file__).resolve().parent / "scenarios"
TOOLS = ("docker", "dockerd", "unshare", "nsenter", "ip", "ss", "tc", "nft", "iptables")
SIGNALS = (signal.SIGHUP, signal.SIGINT, signal.SIGTERM)


class Stopped(SystemExit):
    """A signal says stop. Whoever sends it may not wait long (verify/run.py: 10 s), so the world goes and nothing else is
    done on the way out."""


def stopped(number: int, _: object) -> None:
    """The first signal unwinds; more of them change nothing, or the world would stay."""
    for n in SIGNALS:
        signal.signal(n, signal.SIG_IGN)
    raise Stopped(128 + number)


@contextmanager
def own_docker() -> Iterator[None]:
    """The lab's own docker daemon, for the time a command needs it (lab111/daemon.py)."""
    try:
        daemon.join(world.tidy)
        yield
    finally:
        daemon.leave(world.tidy, world.kept)


def scenarios() -> dict[str, ModuleType]:
    """The scenario files by id, in order. A file is ``<id>_<name>.py`` with ``TITLE``, ``IMAGES``, ``MEMORY`` (GB, what its
    machines may have together) and ``run(world, c)``."""
    out = {}
    for f in sorted(SCENARIOS.glob("s*_*.py"), key=lambda p: (int(p.name[1:p.name.index("_")]), p.name)):
        spec = importlib.util.spec_from_file_location(f"lab111_scenario_{f.stem}", f)
        module = importlib.util.module_from_spec(spec)  # type: ignore[arg-type]
        spec.loader.exec_module(module)  # type: ignore[union-attr]
        out[f.name.split("_")[0]] = module
    return out


def cannot_run() -> str:
    """Why no world can be built on this box now, or nothing."""
    if os.geteuid() != 0:
        return "needs root (cgroup directories, nftables, network namespaces)"
    absent = [t for t in TOOLS if not shutil.which(t)]
    if absent:
        return f"needs {', '.join(absent)}"
    try:
        release.load()
    except LabError as e:
        return str(e)
    return ""


def bring(names: list[str]) -> str:
    """Has these images in the lab's docker. Why not, or nothing."""
    images.deliver(["channel", *names])
    absent = images.missing(["channel", *names])
    return f"no image for {', '.join(absent)} (lab.py images)" if absent else ""


def evidence(w: world.World, sid: str) -> Path:
    """Every machine's journals and the companions' output, in a folder outside the tree: what a red run leaves
    (``lab.py down --all`` removes them)."""
    out = home() / "evidence" / f"{sid}-{w.run}"
    out.mkdir(parents=True)
    for box in w.boxes.values():
        try:
            text = box.log()
            if isinstance(box, world.Machine) and box.running():
                text += box.exec("journalctl", "--no-pager", "-b", timeout=60).stdout + "\n== 111node ==\n" + box.journal()
        except LabError as e:
            text = str(e)
        (out / f"{box.name}.log").write_text(text)
    return out


def run_one(sid: str, module: ModuleType, keep: bool) -> int:
    """One scenario in a world of its own."""
    c = Checks(sid.upper())
    w = world.World(module.MEMORY)
    try:
        c.tell("the scenario", lambda c: module.run(w, c))
        if c.failed:
            c.note(f"scratch kept at {evidence(w, sid)}")
        if keep:
            w.keep()
            c.note(f"world kept: lab.py status, lab.py exec <machine> [cmd], lab.py down {w.run}")
    finally:
        if not (keep and world.kept(w.run)):
            w.down()
    return c.finish()


def cmd_run(args: argparse.Namespace) -> int:
    """The isolation self-check, then the scenarios named (all of them without a name)."""
    known = scenarios()
    wanted = [i.lower() for i in args.ids] or list(known)
    unknown = [i for i in wanted if i not in known]
    if unknown:
        raise LabError(f"no scenario {', '.join(unknown)} (there are: {', '.join(known)})")
    needed = list(dict.fromkeys(i for sid in wanted for i in known[sid].IMAGES))
    why = cannot_run()
    if why:
        print(f"LAB SKIPPED: {why}")
        return 0
    with own_docker():
        why = bring(needed)
        if why:
            print(f"LAB SKIPPED: {why}")
            return 0
        if world.runs():
            print("note: another world is up (lab.py status, lab.py down)", flush=True)
        now = release.load()
        print(f"note: releases {now['current']} / {now['next']} / {now['broken']} of tree {now['tree']}, "
              f"node binary {now['binary'][:12]}", flush=True)
        if isolation.check(next((i for i in needed if i in images.DISTROS), "debian")):
            print("LAB RED: the lab is not isolated on this box; nothing was run: 1 FAIL")
            return 1
        if len(wanted) == 1:
            return run_one(wanted[0], known[wanted[0]], args.keep)
        return run_together(wanted, {sid: known[sid].MEMORY for sid in wanted}, args.jobs, args.keep)


def memory_free() -> float:
    """How many GB the box can give away now, two of them left to itself."""
    said = dict(line.split(":", 1) for line in Path("/proc/meminfo").read_text().splitlines())
    return int(said["MemAvailable"].split()[0]) / (1 << 20) - 2


def run_together(wanted: list[str], needs: dict[str, float], jobs: int, keep: bool) -> int:
    """Several scenarios at once, as many as ``jobs`` and the box's memory allow, each in a process of its own (``one``). What
    each says comes in one piece when it is over."""
    room, waiting, worst = memory_free(), list(wanted), 0
    running: dict[str, tuple[subprocess.Popen[bytes], Any]] = {}
    try:
        while waiting or running:
            for sid in list(waiting):
                if not running or (len(running) < jobs and sum(needs[s] for s in (sid, *running)) <= room):
                    out = tempfile.TemporaryFile()
                    cmd = [sys.executable, "-I", "-B", __file__, "one", sid, *(["--keep"] if keep else [])]
                    running[sid] = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=out, stderr=out), out
                    waiting.remove(sid)
            for sid, (proc, out) in list(running.items()):
                if proc.poll() is not None:
                    del running[sid]
                    with out:
                        out.seek(0)
                        print(out.read().decode("utf-8", "replace"), end="", flush=True)
                    if proc.returncode < 0:
                        print(f"FAIL: the scenario ends by itself (signal {-proc.returncode})\nLAB {sid.upper()} RED: 1 FAIL")
                    worst = max(worst, abs(proc.returncode))
            time.sleep(0.2)
    finally:
        for proc, _ in running.values():  # each takes its own world down
            proc.terminate()
        for proc, _ in running.values():
            proc.wait()
    return worst


def cmd_one(args: argparse.Namespace) -> int:
    """One scenario, for ``run``, which has made the isolation check and holds the daemon."""
    with own_docker():
        return run_one(args.id, scenarios()[args.id], args.keep)


def cmd_list(_: argparse.Namespace) -> int:
    """The scenarios."""
    for sid, module in scenarios().items():
        print(f"{sid.upper():4} {module.TITLE}")
    return 0


def cmd_images(args: argparse.Namespace) -> int:
    """Fetches and builds; the only command that uses the network."""
    images.move_pins() if args.move_pins else images.fetch(args.names)
    return 0


def cmd_release(args: argparse.Namespace) -> int:
    """Signs the three releases."""
    for name, value in (("--bin", args.bin), ("--agent", args.agent)):
        if not value:
            raise LabError(f"{name} (or LAB111_{name[2:].upper()}) says which binary to release")
    release.make(Path(args.bin), Path(args.agent))
    return 0


def cmd_up(args: argparse.Namespace) -> int:
    """A world for a person: a channel and machines on one LAN, 111 installed on each."""
    pairs = [m.split(":", 1) for m in args.machines.split(",")]
    if any(len(p) != 2 or p[1] not in images.DISTROS for p in pairs):
        raise LabError("--machines is name:distro[,name:distro]…, a distro one of " + ", ".join(images.DISTROS))
    why = cannot_run()
    if why:
        raise LabError(why)
    with own_docker():
        why = bring([d for _, d in pairs])
        if why:
            raise LabError(why)
        if isolation.check(pairs[0][1]):
            return 1
        w = world.World()
        try:
            lan = w.lan("lan-a")
            w.channel([lan])
            for name, distro in pairs:
                m = w.machine(name, distro, [lan])
                if not args.bare:
                    got = Node(m).install()
                    if got.returncode:
                        raise LabError(f"the install on {name} failed:\n{(got.stdout + got.stderr)[-1500:]}")
                print(f"{name}: {distro} at {m.ip(lan)}{'' if args.bare else ', 111 installed'}", flush=True)
            w.keep()
        except BaseException:
            w.down()
            raise
        print(f"world {w.run} is up: lab.py exec {pairs[0][0]}, lab.py status, lab.py down {w.run}")
    return 0


def anything() -> bool:
    """Whether a run is, or was, there at all: without one the daemon need not be started to say so."""
    if os.geteuid() != 0:
        raise LabError("needs root")
    return any(world.ledger("").iterdir())


def cmd_exec(args: argparse.Namespace) -> int:
    """A shell or a command on a machine of a world that is up."""
    if not anything():
        raise LabError("nothing is up")
    with own_docker():
        boxes = inspect("container", *ids("container", f"{LABEL}={args.world}" if args.world else LABEL))
        found = [b for b in boxes if b["Config"]["Labels"].get(f"{LABEL}.machine") == args.machine]
        if len(found) != 1:
            raise LabError(f"{'no' if not found else 'more than one'} machine {args.machine} "
                           "(lab.py status; --world picks one)")
        tty = ["-it"] if sys.stdin.isatty() else ["-i"]
        who = ["-u", args.user, "-w", "/root" if args.user == "root" else f"/home/{args.user}"]
        for n in SIGNALS:
            signal.signal(n, signal.SIG_DFL)
        return subprocess.call(["docker", "exec", *tty, *who, found[0]["Id"], "sh", "-c", world.LOGIN, "sh",
                                *(args.cmd or ["sh", "-l"])],
                               env=clean_env() | {k: v for k, v in os.environ.items() if k == "TERM"})


def cmd_status(_: argparse.Namespace) -> int:
    """What is up."""
    if not anything():
        print("nothing is up")
        return 0
    with own_docker():
        boxes = inspect("container", *ids("container", LABEL))
        for b in sorted(boxes, key=lambda b: b["Name"]):
            labels = b["Config"]["Labels"]
            nets = ", ".join(f"{n.removeprefix(f'{LABEL}-{labels[LABEL]}-')} {v['IPAddress'] or 'off'}"
                             for n, v in b["NetworkSettings"]["Networks"].items())
            print(f"{labels[LABEL]:8} {labels.get(f'{LABEL}.machine', '?'):10} "
                  f"{labels.get(f'{LABEL}.distro', 'companion'):10} {b['State']['Status']:8} {nets}")
        for name in set(world.runs()) - {b["Config"]["Labels"][LABEL] for b in boxes}:
            print(f"{name:8} no machine, but something of it is left (lab.py down {name})")
    return 0


def cmd_down(args: argparse.Namespace) -> int:
    """Removes a world, or with --all every one and what red runs left."""
    if not args.world and not args.all:
        raise LabError("which world? (lab.py status; --all for every one)")
    if args.all:
        shutil.rmtree(home() / "evidence", ignore_errors=True)
    if not anything():
        return 0
    with own_docker():
        for name in world.runs() if args.all else [args.world]:
            for what in world.remove(name):
                print(f"removed {what}")
    return 0


def cmd_guard(_: argparse.Namespace) -> int:
    """Waits until nobody uses the lab's docker any more, then cleans up and stops it. ``run`` and the others start it."""
    daemon.guard(world.tidy, world.kept)
    return 0


def main(argv: list[str]) -> int:
    """Parses and runs one command."""
    p = argparse.ArgumentParser(prog="lab.py", description=__doc__)
    sub = p.add_subparsers(dest="command", required=True)
    s = sub.add_parser("images", help="fetch and build what a run needs (the only online step)")
    s.add_argument("names", nargs="*", help="only these: debian fedora arch channel ntfy llama meshtastic")
    s.add_argument("--move-pins", action="store_true", help="look the tags up again and rewrite images/pins.toml")
    s.set_defaults(do=cmd_images)
    s = sub.add_parser("release", help="sign N, a good N+1 and a broken N+2 with the DEV-ONLY key")
    s.add_argument("--bin", default=os.environ.get("LAB111_BIN", ""), help="the static 111 binary (LAB111_BIN)")
    s.add_argument("--agent", default=os.environ.get("LAB111_AGENT", ""), help="the static 111-agent (LAB111_AGENT)")
    s.set_defaults(do=cmd_release)
    s = sub.add_parser("run", help="run scenarios, each in its own world, several at once")
    s.add_argument("ids", nargs="*")
    s.add_argument("--keep", action="store_true", help="leave each world up")
    s.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 1) // 2), help="scenarios at once (default %(default)s)")
    s.set_defaults(do=cmd_run)
    s = sub.add_parser("one")
    s.add_argument("id")
    s.add_argument("--keep", action="store_true")
    s.set_defaults(do=cmd_one)
    sub.add_parser("list", help="the scenarios").set_defaults(do=cmd_list)
    s = sub.add_parser("up", help="a world to look around in")
    s.add_argument("--machines", default="hub:debian,a1:fedora,a2:arch")
    s.add_argument("--bare", action="store_true", help="do not install 111")
    s.set_defaults(do=cmd_up)
    s = sub.add_parser("exec", help="a shell or a command on a machine")
    s.add_argument("--world", default="")
    s.add_argument("--user", default="lab")
    s.add_argument("machine")
    s.add_argument("cmd", nargs=argparse.REMAINDER)
    s.set_defaults(do=cmd_exec)
    sub.add_parser("status", help="what is up").set_defaults(do=cmd_status)
    sub.add_parser("guard").set_defaults(do=cmd_guard)
    s = sub.add_parser("down", help="remove a world")
    s.add_argument("world", nargs="?", default="")
    s.add_argument("--all", action="store_true")
    s.set_defaults(do=cmd_down)
    args = p.parse_args(argv)
    for n in SIGNALS:
        signal.signal(n, stopped)
    home().mkdir(parents=True, exist_ok=True)
    try:
        return args.do(args)
    except Stopped as e:  # all is cleaned up by now; a story's thread would still wait for what a dead machine will not do
        sys.stdout.flush()
        os._exit(int(e.code or 0))
    except LabError as e:
        print(f"lab: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
