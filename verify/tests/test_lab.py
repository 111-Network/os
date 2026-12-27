"""The lab's pure parts (verify/lab): the isolation audit, the address plan, the releases' bytes, what it reads and says.

No docker, no network and no root here: a container is the JSON ``docker inspect`` prints, a release is a small tree in
memory. What only a real run shows is the lab's own isolation check and its scenarios (verify/lab/README.md)."""

from __future__ import annotations

import copy
import importlib.util
import io
import ipaddress
import json
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

LAB = Path(__file__).resolve().parents[1] / "lab"
if str(LAB) not in sys.path:
    sys.path.insert(0, str(LAB))

from lab111 import contract, daemon, images, links, node, release, world  # noqa: E402
from lab111.checks import Checks  # noqa: E402
from lab111.docker import LabError  # noqa: E402
from t111 import adapters  # noqa: E402


def load(path: Path) -> Any:
    """A module by its file."""
    spec = importlib.util.spec_from_file_location(f"lab_test_{path.stem}", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BOX = {
    "HostConfig": {"Privileged": False, "CapAdd": ["CAP_SYS_ADMIN", "CAP_NET_ADMIN"], "CapDrop": ["ALL"], "Memory": 1 << 30,
                   "PidsLimit": 1024, "NanoCpus": 2_000_000_000, "NetworkMode": "111lab-r1-lan", "PortBindings": {}},
    "Mounts": [{"Type": "bind", "Source": "/sys/fs/cgroup/unified/lab111/111lab-r1-hub", "RW": True},
               {"Type": "bind", "Source": "/cache/releases", "RW": False}],
    "NetworkSettings": {"Networks": {"111lab-r1-lan": {}}},
    "Config": {"Env": ["PATH=/bin", "container=docker", "LAB111_ROUTER=10.111.1.1", "FGC=f43"]},
}
"""A lab machine as ``docker inspect`` shows it."""
INTERNAL = {"111lab-r1-lan": True}


class Isolation(unittest.TestCase):
    """``world.audit``: every rule has a container that breaks it, and the lab's own machine breaks none."""

    def audit(self, change: Any = None, networks: dict[str, bool] | None = None) -> list[str]:
        box = copy.deepcopy(BOX)
        if change:
            change(box)
        return world.audit(box, INTERNAL if networks is None else networks, ["FGC=f43"])

    def test_a_lab_machine_breaks_no_rule(self) -> None:
        self.assertEqual(self.audit(), [])

    def test_each_rule_catches_its_breach(self) -> None:
        host = "HostConfig"
        for change, word in (
            (lambda b: b[host].update(Privileged=True), "privileged"),
            (lambda b: b[host].update(CapAdd=["CAP_SYS_TIME"]), "capabilities"),
            (lambda b: b[host].update(CapAdd=["ALL"]), "capabilities"),
            (lambda b: b[host].update(CapDrop=None), "drop"),
            (lambda b: b[host].update(PortBindings={"80/tcp": [{}]}), "port"),
            (lambda b: b[host].update(PublishAllPorts=True), "port"),
            (lambda b: b[host].update(Memory=0), "limit"),
            (lambda b: b[host].update(PidsLimit=None), "limit"),
            (lambda b: b[host].update(NanoCpus=0), "limit"),
            (lambda b: b[host].update(NetworkMode="host"), "NetworkMode"),
            (lambda b: b[host].update(PidMode="host"), "PidMode"),
            (lambda b: b[host].update(Devices=[{}]), "device"),
            (lambda b: b["Mounts"].append({"Type": "bind", "Source": "/run/docker.sock", "RW": False}), "socket"),
            (lambda b: b["Mounts"].append({"Type": "bind", "Source": "/etc", "RW": True}), "/etc"),
            (lambda b: b["Mounts"].append({"Type": "bind", "Source": "/home/x/lab111/y", "RW": True}), "/home"),
            (lambda b: b["Mounts"].append({"Type": "bind", "Source": "/sys/fs/cgroup/lab111/../..", "RW": True}), "/sys"),
            (lambda b: b["Config"]["Env"].append("HTTPS_PROXY=x"), "HTTPS_PROXY"),
        ):
            with self.subTest(word):
                self.assertIn(word, " ".join(self.audit(change)))
        self.assertIn("not internal", self.audit(networks={"111lab-r1-lan": False})[0])
        self.assertIn("not internal", self.audit(networks={})[0])

    def test_the_clock_and_the_kernel_stay_out_of_reach(self) -> None:
        self.assertFalse({"SYS_TIME", "SYS_MODULE", "SYS_RAWIO", "SYS_PTRACE", "SYS_BOOT"} & set(world.CAPS))

    def test_the_limits_are_read_from_the_kernel_the_tightest_counts(self) -> None:
        def tree(files: dict[str, str]) -> Path:
            root = Path(self.enterContext(tempfile.TemporaryDirectory()))
            for name, text in files.items():
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(text)
            return root

        v2 = {"proc/7/cgroup": "0::/lab111/m/init.scope\n", "proc/mounts": "none /cg cgroup2 rw 0 0\n",
              "cg/lab111/m/memory.max": "1048576\n", "cg/lab111/m/cpu.max": "50000 100000\n",
              "cg/lab111/m/init.scope/memory.max": "max\n", "cg/lab111/pids.max": "9\n"}
        self.assertEqual(world.bounds(7, tree(v2)), {"memory": 1048576, "cpu": 0.5, "pids": 9})
        v1 = {"proc/7/cgroup": "3:memory:/docker/c\n2:cpu,cpuacct:/docker/c\n0::/lab111/m\n",
              "proc/mounts": "none /cg/memory cgroup rw,memory 0 0\nnone /cg/cpu cgroup rw,cpu,cpuacct 0 0\n"
                             "none /cg/u cgroup2 rw 0 0\n",
              "cg/memory/docker/c/memory.limit_in_bytes": "4096\n", "cg/memory/memory.limit_in_bytes": "9223372036854771712\n",
              "cg/cpu/docker/c/cpu.cfs_quota_us": "200000\n", "cg/cpu/docker/c/cpu.cfs_period_us": "100000\n",
              "cg/cpu/cpu.cfs_quota_us": "-1\n", "cg/cpu/cpu.cfs_period_us": "100000\n", "cg/u/lab111/m/cgroup.procs": ""}
        self.assertEqual(world.bounds(7, tree(v1)), {"memory": 4096, "cpu": 2})
        bare = {k: v for k, v in v2.items() if k.startswith("proc")} | {"cg/lab111/m/cgroup.procs": ""}
        self.assertEqual(world.bounds(7, tree(bare)), {}, "no limit is no answer, not a pass")

    def test_on_cgroup_v2_the_limits_are_written_and_stay_out_of_the_machines_reach(self) -> None:
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "cgroup.controllers").write_text("cpu memory pids\n")
        m = world.Machine(mock.Mock(run="r1"), "hub", [], {})
        m.limits = {"memory.max": 1 << 20, "pids.max": 9}
        given: list[str] = []
        with mock.patch.object(world, "cgroup_root", lambda: root), \
                mock.patch.object(world.os, "chown", lambda path, *_: given.append(Path(path).name)):
            m.fresh_cgroup()
        mine = root / "lab111/111lab-r1-hub"
        self.assertEqual((mine / "memory.max").read_text(), str(1 << 20))
        self.assertIn("+memory", (root / "lab111/cgroup.subtree_control").read_text())
        self.assertEqual(set(given), {mine.name, "cgroup.procs", "cgroup.subtree_control", "cgroup.threads"})

    def test_only_the_runs_own_firewall_lines_go(self) -> None:
        chain = ('-N DOCKER-USER\n-A DOCKER-USER -s 10.0.0.1/32 -j DROP\n'
                 '-A DOCKER-USER -i l1 -o l1 -m comment --comment "111lab=r1" -j ACCEPT\n'
                 '-A DOCKER-USER -i l2 -o l2 -m comment --comment "111lab=r11" -j ACCEPT\n')
        self.assertEqual(world.firewall_lines(chain, "r1"),
                         [["DOCKER-USER", "-i", "l1", "-o", "l1", "-m", "comment", "--comment", "111lab=r1", "-j", "ACCEPT"]])
        self.assertEqual(world.firewall_lines(chain, "r2"), [])

    def test_no_range_in_use_is_taken(self) -> None:
        used = [ipaddress.ip_network(n) for n in ("10.111.1.0/24", "10.111.2.128/25", "172.17.0.0/16")]
        self.assertEqual(str(world.pick(world.LANS, used)), "10.111.3.0/24")
        with self.assertRaises(LabError):
            world.pick(world.LANS, [ipaddress.ip_network("10.0.0.0/8")])
        self.assertFalse(any(w.is_global for w in world.WANS), "the WAN plays the internet with addresses nobody owns")


class Images(unittest.TestCase):
    """What is fetched, and by which name."""

    def test_every_pin_is_a_digest(self) -> None:
        pinned = images.pins(images.PINS.read_text())
        self.assertLessEqual({"debian", "fedora", "arch", "alpine"}, set(pinned))
        self.assertTrue(all("@sha256:" in ref for ref in pinned.values()))
        with self.assertRaises(LabError):
            images.pins('[x]\nref = "x:latest"\n')

    def test_the_rns_lock_is_the_helpers_without_lxmf(self) -> None:
        source = images.LXMF_LOCK.read_text()
        lock = images.rns_lock(source)
        names = {ln.split("==")[0] for ln in lock.splitlines() if "==" in ln}
        self.assertEqual({ln.split("==")[0] for ln in source.splitlines() if "==" in ln and not ln.startswith("#")} - names,
                         {"lxmf"})
        self.assertNotIn("\n#", lock)
        self.assertEqual(lock.count("--hash="), source.count("--hash=") - source.split("lxmf==")[1].split("\n#")[0]
                         .count("--hash="))


class Releases(unittest.TestCase):
    """The bytes of a release."""

    def test_a_production_key_signs_nothing(self) -> None:
        fixture = "untrusted comment: minisign public key X\nRWQdev\n"
        self.assertEqual(release.dev_key("RWQdev\n", fixture), "RWQdev")
        for anchor in ("RWQprod\n", ""):
            with self.assertRaises(LabError):
                release.dev_key(anchor, fixture)

    def test_versions_keep_their_length(self) -> None:
        self.assertEqual([release.after("2026.12.30", d) for d in (0, 1, 2)], ["2026.12.30", "2026.12.31", "2027.01.01"])
        self.assertEqual(release.patched(b"..2026.12.24..2026.12.24", "2026.12.24", "2026.12.25"),
                         b"..2026.12.25..2026.12.25")
        for old, new in (("2026.12.24", "2026.12.24.1"), ("2026.01.01", "2026.01.02")):
            with self.assertRaises(LabError):
                release.patched(b"2026.12.24", old, new)

    def test_the_payload_lists_every_file_and_packs_alike(self) -> None:
        tree = {"share/kb/a.md": (b"a", 0o644), "bin/111": (b"\x7fELF", 0o755)}
        tree["share/payload.manifest"] = (release.listing(tree), 0o644)
        packed = release.tarball(tree)
        self.assertEqual(packed, release.tarball(dict(reversed(tree.items()))))
        with tarfile.open(fileobj=io.BytesIO(packed)) as tar:
            self.assertEqual(tar.getnames(), ["bin/111", "share/kb/a.md", "share/payload.manifest"])
            self.assertEqual(tar.getmember("bin/111").mode, 0o755)
        self.assertEqual([ln[66:] for ln in tree["share/payload.manifest"][0].decode().splitlines()],
                         ["bin/111", "share/kb/a.md"])

    def test_the_knowledge_base_ships_entries_not_the_layers_papers(self) -> None:
        kb = release.knowledge(images.REPO / "0-knowledge")
        self.assertIn("llms.txt", kb)
        self.assertFalse({"README.md", "AGENTS.md", "TASKS.md"} & set(kb))
        self.assertFalse([p for p in kb if p.startswith("_meta")])


class Channel(unittest.TestCase):
    """images/channel/server.py: which file a request names."""

    def test_only_the_release_and_the_mirror_are_served(self) -> None:
        server = load(LAB / "images/channel/server.py")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            server.RELEASES, server.MIRROR, server.STABLE_FILE = root / "releases", root / "mirror", root / "stable"
            v = server.RELEASES / "v2026.12.24"
            v.mkdir(parents=True)
            (server.MIRROR / "pypi").mkdir(parents=True)
            (server.MIRROR / "pypi" / "charset_normalizer-3.5.2-py3-none-any.whl").write_text("w")
            sha = "ab" * 32
            for name, text in (("install.sh", "s"), (server.MANIFEST, "m"), ("kb.tar.gz", "k"),
                               ("blobs", f"{sha}  kb.tar.gz\n{'cd' * 32}  ../../secret\n")):
                (v / name).write_text(text)
            (root / "secret").write_text("no")
            site = "install.111.network"
            self.assertIsNone(server.resolve(site, "/install.sh"), "nothing is stable yet")
            server.STABLE_FILE.write_text("2026.12.24\n")
            for path, name in (("/install.sh", "install.sh"), (f"/stable/{server.MANIFEST}", server.MANIFEST),
                               ("/v2026.12.24/kb.tar.gz", "kb.tar.gz"), (f"/stable/blob/{sha}", "kb.tar.gz")):
                self.assertEqual(server.resolve(site, path), (v / name).resolve(), path)
            for path in ("/", "/stable/", "/v2026.12.24/../../secret", "/v2026.12.24/", f"/stable/blob/{'cd' * 32}",
                         "/stable/blob/ab", "/../secret", "/stable/kb.tar.gz"):
                self.assertIsNone(server.resolve(site, path), path)
            self.assertIsNone(server.resolve("mirror.lab111", "/../secret"))
            self.assertIn("charset_normalizer-3.5.2", server.simple_index("/pypi/simple/charset-normalizer/"))
            self.assertIsNone(server.simple_index("/pypi/simple/requests/"))


class Links(unittest.TestCase):
    """The nftables text of a world's faults."""

    PORTS = {("a", "lan"): "veth1", ("b", "lan"): "veth2"}

    def test_a_partition_drops_everything_and_loss_a_share(self) -> None:
        text = links.ruleset("lab111_r1", [links.Rule("lan", "a", "b", 100), links.Rule("lan", "b", "a", 30)], self.PORTS)
        self.assertIn('iifname "veth1" oifname "veth2" counter drop', text)
        self.assertIn('iifname "veth2" oifname "veth1" numgen random mod 100 < 30 counter drop', text)
        self.assertTrue(text.startswith("table bridge lab111_r1\ndelete table bridge lab111_r1\n"))

    def test_a_machine_that_is_off_has_no_line_and_no_rule_leaves_no_table(self) -> None:
        gone = links.ruleset("t", [links.Rule("lan", "a", "c", 100)], self.PORTS)
        self.assertEqual(gone, links.ruleset("t", [], {}))
        self.assertNotIn("chain", gone)


    def test_a_cut_cable_stays_cut_through_a_power_cut(self) -> None:
        said: list[list[str]] = []
        lan = mock.Mock()
        lan.name = "lan"
        m = mock.Mock(nets=[lan], **{"running.return_value": True})
        m.name = "a"
        with mock.patch.object(links, "run", lambda cmd, **_: said.append(cmd)), \
                mock.patch.object(links.Links, "port", lambda *_: ("eth0", "veth1")):
            w = links.Links("t")
            w.machines["a"] = m
            w.cut(m, lan)
            w.apply(m)
            self.assertEqual([c[-1] for c in said if c[0] == "ip"], ["down", "down"])
            w.plug(m, lan)
            w.apply(m)
            self.assertEqual([c[-1] for c in said if c[0] == "ip"], ["down", "down", "up", "up"])


class LastOut(unittest.TestCase):
    """daemon.py: who stops the lab's docker, and when nobody does."""

    def setUp(self) -> None:
        self.did: list[str] = []
        here = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for name, fake in (("folder", lambda: here), ("pid", lambda: 1), ("_enter", lambda: None),
                           ("stop", lambda: self.did.append("stop")), ("_lock", None)):
            self.enterContext(mock.patch.object(daemon, name, fake))
        self.lock = here / "lock"

    def leave(self, kept: bool = False) -> list[str]:
        daemon._lock = open(self.lock, "a", encoding="utf-8")
        daemon.fcntl.flock(daemon._lock, daemon.fcntl.LOCK_SH)
        self.did.clear()
        daemon.leave(lambda: self.did.append("tidy"), lambda: kept)
        return self.did

    def test_the_last_one_cleans_up_when_there_is_no_guardian(self) -> None:
        self.assertEqual(self.leave(), ["tidy", "stop"])

    def test_a_kept_world_keeps_the_daemon(self) -> None:
        self.assertEqual(self.leave(kept=True), ["tidy"])

    def test_nobody_touches_what_another_still_uses(self) -> None:
        with open(self.lock, "a", encoding="utf-8") as other:
            daemon.fcntl.flock(other, daemon.fcntl.LOCK_SH)
            self.assertEqual(self.leave(), [])


class Reading(unittest.TestCase):
    """What comes back from a node."""

    def test_an_answer_is_the_last_head_and_its_body(self) -> None:
        raw = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\n\r\n{\"id\": \"m1\"}"
        got = node.parse_response(raw)
        self.assertEqual((got.status, got.headers["content-type"], got.json), (202, "application/json", {"id": "m1"}))
        self.assertEqual(node.parse_response("").status, 0)
        self.assertIsNone(node.parse_response("HTTP/1.1 204 No Content\r\n\r\n").json)

    def test_only_whole_frames_count(self) -> None:
        text = (': hi\n\nevent: message\ndata: {"change": "new"}\n\n'
                'event: contact\ndata: {"a":\ndata: 1}\n\nevent: message\ndata: {')
        self.assertEqual(node.parse_events(text), [{"event": "message", "change": "new"}, {"event": "contact", "a": 1}])
        self.assertEqual(node.parse_events(text, "contact"), [{"event": "contact", "a": 1}])

    def test_the_repos_baseline_decides_which_ports_may_be_open(self) -> None:
        base = contract.baseline(contract.BASELINE.read_text())
        self.assertEqual(base.required(), [11180])
        self.assertEqual(base.unexpected(80, set(), False), "")
        self.assertEqual(base.unexpected(11182, {"111-agent"}, False), "")
        for port, running, fabric in ((11182, set(), False), (11183, set(), False), (11200, {"rnsd"}, True),
                                      (4242, set(), True)):
            self.assertTrue(base.unexpected(port, running, fabric), port)
        self.assertEqual(base.unexpected(11183, set(), True), "")


class Saying(unittest.TestCase):
    """The lines a scenario prints, and that the repo's runner reads them as meant."""

    def checks(self) -> tuple[Checks, io.StringIO, Path]:
        out = io.StringIO()
        records = Path(self.enterContext(tempfile.TemporaryDirectory())) / "records"
        return Checks("S1", out, str(records)), out, records

    def test_red_green_and_nothing(self) -> None:
        c, out, records = self.checks()
        c.phase("p")
        self.assertTrue(c.equal(1, 1, "one"))
        c.skip("two", "not built: Layer 9 row D10")
        self.assertEqual(c.finish(), 0)
        self.assertFalse(c.that(False, "three", {"why": "x"}))
        self.assertEqual(c.finish(), 1)
        lines = out.getvalue().splitlines()
        self.assertEqual(lines, ["== p", "ok: one", "SKIPPED: two (not built: Layer 9 row D10)",
                                 "LAB S1 GREEN (1 ok, 1 skipped)", "FAIL: three", 'note:   {"why": "x"}',
                                 "LAB S1 RED: 1 FAIL"])
        self.assertRegex(lines[3], adapters._GREEN_CLOSE_RE)
        self.assertEqual(adapters._RED_CLOSE_RE.match(lines[6])["n"], "1")
        got = [json.loads(ln) for ln in records.read_text().splitlines()]
        self.assertEqual([(r["status"], r["phase"]) for r in got], [("ok", "p"), ("SKIPPED", "p"), ("FAIL", "p")])
        self.assertTrue(all(r["status"] in adapters.EMIT_STATUSES for r in got))
        empty, said, _ = self.checks()
        self.assertEqual(empty.finish(), 0)
        self.assertRegex(said.getvalue(), adapters._SKIPPED_CLOSE_RE)

    def test_time_running_out_says_what_was_there(self) -> None:
        c, out, _ = self.checks()
        c.until(lambda: (False, {"state": "queued"}), "it arrives", deadline=0.01, every=0.01)
        c.until(lambda: 1 / 0, "it answers", deadline=0.01, every=0.01)
        self.assertIn('last seen: {"state": "queued"}', out.getvalue())
        self.assertIn("ZeroDivisionError", out.getvalue())
        self.assertEqual(len(c.failed), 2)

    def test_no_answer_is_not_nothing_happened(self) -> None:
        c, out, _ = self.checks()
        self.assertTrue(c.stays(lambda: (True, 1), "quiet", 0.01, 0.01))
        self.assertFalse(c.stays(lambda: 1 / 0, "no answer", 0.01, 0.01))
        self.assertIn("ZeroDivisionError", out.getvalue())

    def test_stories_side_by_side_do_not_mix_and_do_not_stop_each_other(self) -> None:
        c, out, records = self.checks()

        def works(c: Checks) -> None:
            c.phase("a")
            c.ok("one")

        def stops(c: Checks) -> None:
            c.phase("b")
            c.need(False, "two")
            c.ok("never")

        def lab_fails(c: Checks) -> None:
            raise LabError("no docker")

        c.beside({"a": works, "b": stops, "x": lab_fails, "y": lambda c: c.ok(1 / 0)})
        text = out.getvalue()
        self.assertIn("== a\nok: one\n", text)
        self.assertIn("== b\nFAIL: two\nnote: b stopped: the rest means nothing without 'two'\n", text)
        self.assertIn("FAIL: the lab itself works (x)\nnote:   no docker\n", text)
        self.assertIn("ZeroDivisionError", text)
        self.assertEqual((c.passed, len(c.failed)), (1, 3))
        self.assertEqual({(r["phase"], r["status"]) for r in map(json.loads, records.read_text().splitlines())},
                         {("a", "ok"), ("b", "FAIL"), ("", "FAIL")})

    def test_a_blind_control_stops_the_scenario(self) -> None:
        c, out, _ = self.checks()
        c.control(True, "it sees")
        with self.assertRaises(Checks.Stop):
            c.control(False, "it does not see")
        self.assertIn("FAIL: control: it does not see", out.getvalue())


class Scenarios(unittest.TestCase):
    """Every scenario file has what ``lab.py`` asks of it."""

    def test_each_has_a_title_images_and_a_run(self) -> None:
        found = load(LAB / "lab.py").scenarios()
        self.assertEqual(list(found)[:2], ["s1", "s2"])
        self.assertEqual(len(found), len(list((LAB / "scenarios").glob("*.py"))), "two files share an id")
        built = {*images.DISTROS, *images.COMPANIONS, "channel", "python"}
        for sid, module in found.items():
            with self.subTest(sid):
                self.assertTrue(module.TITLE and callable(module.run))
                self.assertLessEqual(set(module.IMAGES), built)
                self.assertGreater(module.MEMORY, 0)

    def test_scenarios_share_the_box_only_while_they_fit(self) -> None:
        lab = load(LAB / "lab.py")
        up: list[str] = []
        together: list[set[str]] = []

        class Child:
            def __init__(self, cmd: list[str], **_: Any) -> None:
                self.sid, self.returncode, self.looks = cmd[cmd.index("one") + 1], int(cmd[-1] == "s3"), 0
                up.append(self.sid)
                together.append(set(up))

            def poll(self) -> int | None:
                self.looks += 1
                if self.looks < 2:
                    return None
                up.remove(self.sid)
                return self.returncode

        needs = {"s1": 7, "s2": 4.5, "s3": 4, "s4": 20}
        with mock.patch.object(lab, "memory_free", lambda: 12), mock.patch.object(lab.subprocess, "Popen", Child), \
                mock.patch.object(lab.time, "sleep", lambda _: None):
            self.assertEqual(lab.run_together(list(needs), needs, 2, False), 1, "one red makes the run red")
        self.assertEqual(max(map(len, together)), 2)
        self.assertTrue(all(len(t) == 1 or sum(needs[s] for s in t) <= 12 for t in together), together)
        self.assertEqual(set().union(*together), set(needs), "the one that never fits runs alone")

    def test_s1_knows_the_nodes_leftovers_from_the_package_managers(self) -> None:
        s1 = load(LAB / "scenarios/s1_install.py")
        for path in ("/usr/local/bin/111-bootstrap", "/etc/systemd/system/x.service", "/var/lib/111/releases",
                     "/var/log/journal/ab.111node", "/run/systemd/units/invocation:systemd-journald@111node.service"):
            self.assertTrue(s1.ours(path), path)
        for path in ("/var/cache/libdnf5/lab111-85/solv/lab111.solv", "/var/lib/apt/lists/mirror.lab111_debian_._Packages.lz4",
                     "/usr/local/lib/python3.11/x", "/etc/python3/debian_config", "/run/systemd/units/invocation:dbus.service"):
            self.assertFalse(s1.ours(path), path)

    def test_s1_wants_the_payload_out_of_everybody_elses_reach(self) -> None:
        s1 = load(LAB / "scenarios/s1_install.py")
        for is_, good in (("root 755", True), ("root link", True), ("node111 755", False), ("node111 link", False),
                          ("root 775", False), ("root 777", False), ("absent", False)):
            self.assertEqual(s1.roots_alone(is_), good, is_)


if __name__ == "__main__":
    unittest.main()
