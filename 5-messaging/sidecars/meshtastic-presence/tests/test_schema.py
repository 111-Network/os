# SPDX-License-Identifier: GPL-3.0-or-later
"""``presence.schema.json`` on the writing sides (spec section 14): the reader, both ``stub-meshmud.py`` that stand in
for it in the harnesses, and the fake reader inside node111's ``api_v1_meshtastic.rs``. The reading side is
``daemon/meshtastic/presence.rs``, whose tests read the same file.
"""
import json
import os
import random
import re
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import unittest

import presence_schema as ps
from test_presence import KEY, FakeInterface, mp, node

REPO = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", ".."))
SIDECAR = "5-messaging/sidecars/meshtastic-presence"
STUBS = ("4-interface/verify/stub-meshmud.py", "6-transport/verify/devices/stub-meshmud.py")
RUST_FAKE = "1-bootstrap/crates/node111/tests/api_v1_meshtastic.rs"

ROW = ps.SCHEMA["$defs"]["node"]
#: Schema field -> the node dict of the library that carries it.
SOURCE = {
    "snr": lambda v: {"snr": v},
    "rssi": lambda v: {"lastReceived": {"rxRssi": v}},
    "hops_away": lambda v: {"hopsAway": v},
    "last_heard_hint": lambda v: {"lastHeard": v},
    "channel_utilization": lambda v: {"deviceMetrics": {"channelUtilization": v}},
    "lat": lambda v: {"position": {"latitude": v, "longitude": 1.0}},
    "lon": lambda v: {"position": {"latitude": 1.0, "longitude": v}},
    "alt": lambda v: {"position": {"latitude": 1.0, "longitude": 1.0, "altitude": v}},
}


def full_node(num, name="Hilltop"):
    n = node(num, name, "HT", snr=6.75, hopsAway=2, lastHeard=1760000000,
             position={"latitudeI": 515074000, "longitudeI": -1278000, "altitude": 35},
             deviceMetrics={"channelUtilization": 12.3456}, lastReceived={"rxRssi": -97})
    n["user"]["publicKey"] = KEY
    return n


def written(nodes):
    return mp.encode_document(mp.normalize_nodes(nodes))[0]


class ReaderTests(unittest.TestCase):
    def test_a_full_node_has_every_field_and_a_bare_one_the_required_ones(self):
        raw = written({7: full_node(7), 8: node(8)})
        self.assertEqual(ps.errors(raw), [])
        full, bare = json.loads(raw)["nodes"]
        self.assertEqual(set(full), set(ROW["properties"]))
        self.assertEqual(set(full["position"]), set(ROW["properties"]["position"]["properties"]))
        self.assertEqual(set(bare), set(ROW["required"]))

    def test_the_reader_keeps_a_number_exactly_inside_the_schemas_bounds(self):
        rules = dict(ROW["properties"], **ROW["properties"]["position"]["properties"])
        for field, source in SOURCE.items():
            lo, hi = rules[field]["minimum"], rules[field]["maximum"]
            for value, kept in ((lo - 1, False), (lo, True), (hi, True), (hi + 1, False)):
                raw = written({7: node(7, **source(value))})
                self.assertEqual(ps.errors(raw), [], (field, value))
                row = json.loads(raw)["nodes"][0]
                self.assertEqual(field in dict(row, **row.get("position", {})), kept, (field, value))
        num = ps.resolve(ROW["properties"]["num"])
        for value, kept in ((num["minimum"] - 1, 0), (num["minimum"], 1), (num["maximum"], 1), (num["maximum"] + 1, 0)):
            self.assertEqual(len(json.loads(written({value: {}}))["nodes"]), kept, value)

    def test_limits(self):
        self.assertEqual(mp.SCHEMA, ps.FILE["properties"]["schema"]["const"])
        self.assertEqual(mp.MAX_NODES, ps.FILE["properties"]["nodes"]["maxItems"])
        self.assertEqual(mp.MAX_NAME_BYTES, ps.resolve(ROW["properties"]["long_name"])["x-maxUtf8Bytes"])
        self.assertLessEqual(mp.MAX_FILE_BYTES, ps.FILE["x-maxDocumentBytes"])

    def test_the_largest_and_the_strangest_node_lists_conform(self):
        self.assertEqual(ps.errors(written({})), [])
        self.assertEqual(ps.errors(written({n: full_node(n, "€" * 20) for n in range(1, mp.MAX_NODES + 50)})), [])
        rnd = random.Random(1117)
        atoms = [None, True, 0, -1, 7, 2 ** 40, -2.5, 1e9, float("nan"), float("inf"), "", "é" * 30, "a\ud800\u202e\n",
                 KEY, b"b", [], {}]
        keys = {"user": ("longName", "shortName", "publicKey", "id"), "snr": (), "hopsAway": (), "lastHeard": (),
                "position": ("latitudeI", "longitudeI", "latitude", "longitude", "altitude"),
                "deviceMetrics": ("channelUtilization",), "lastReceived": ("rxRssi",)}
        nodes = {}
        for num in range(1, 2000):
            nodes[num] = {k: {s: rnd.choice(atoms) for s in sub} if sub and rnd.random() < 0.9 else rnd.choice(atoms)
                          for k, sub in keys.items()}
        self.assertEqual(ps.errors(written(nodes)), [])

    def test_the_identify_line(self):
        fake = FakeInterface({0x0A0A0A0A: node(0x0A0A0A0A, "é" * 30, "BS")})
        fake.nodesByNum[0x0A0A0A0A]["user"].update({"hwModel": "HELTEC_V3", "publicKey": KEY})
        code, line = mp.run_once("h", 1, 5, connector=lambda h, p, t: fake)
        self.assertEqual((code, ps.errors(line.encode("utf-8"), ps.IDENTIFY)), (0, []))
        rule = ps.IDENTIFY["properties"]["my_node_info"]
        self.assertEqual(set(json.loads(line)["my_node_info"]), set(rule["properties"]))
        bare = FakeInterface({})
        bare.myInfo.pio_env = None
        line = mp.run_once("h", 1, 5, connector=lambda h, p, t: bare)[1]
        self.assertEqual(ps.errors(line.encode("utf-8"), ps.IDENTIFY), [])
        self.assertEqual(set(json.loads(line)["my_node_info"]), set(rule["required"]))


class StubTests(unittest.TestCase):
    def selfcheck(self, stub):
        return subprocess.run([sys.executable, "-I", "-B", stub, "--role", "presence", "--selfcheck"],
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                              timeout=60)

    def test_both_stubs_write_what_the_schema_allows(self):
        for stub in STUBS:
            p = self.selfcheck(os.path.join(REPO, stub))
            self.assertEqual(p.returncode, 0, (stub, p.stdout))
            self.assertIn("selfcheck: ok", p.stdout, stub)

    def test_a_stub_that_drifts_from_the_schema_fails(self):
        for stub, old, new in ((STUBS[0], '"hops_away": hops', '"hops": hops'), (STUBS[0], "-97, 1,", "97, 1,"),
                               (STUBS[1], '"hw_model"', '"hardware"'), (STUBS[1], '"schema": 1', '"schema": 2')):
            with tempfile.TemporaryDirectory(prefix="presence-schema-") as tmp:
                with open(os.path.join(REPO, stub), encoding="utf-8") as f:
                    text = f.read()
                self.assertIn(old, text)
                copy = os.path.join(tmp, stub)
                os.makedirs(os.path.dirname(copy))
                with open(copy, "w", encoding="utf-8") as f:
                    f.write(text.replace(old, new))
                os.makedirs(os.path.dirname(os.path.join(tmp, SIDECAR)))
                os.symlink(os.path.join(REPO, SIDECAR), os.path.join(tmp, SIDECAR))
                p = self.selfcheck(copy)
                self.assertEqual(p.returncode, 1, (stub, new, p.stdout))
                self.assertIn("selfcheck: FAIL", p.stdout, (stub, new))


class RustFakeTests(unittest.TestCase):
    """The fake passes on what that test's board says, so two things are held: the documents it writes around the rows,
    and the field names of the rows (their values may be hostile: that test wants 111d's own cut of a long name)."""

    @classmethod
    def setUpClass(cls):
        with open(os.path.join(REPO, RUST_FAKE), encoding="utf-8") as f:
            cls.rust = f.read()

    def part(self, pattern):
        found = re.findall(pattern, self.rust, re.S | re.M)
        self.assertEqual(len(found), 1, pattern)
        return found[0]

    def output(self, frame, *args):
        """What the fake writes for a board that answers ``want_config`` with ``frame`` and hangs up."""
        want = b"\x94\xc3" + struct.pack(">H", 11) + b"want_config"
        payload = json.dumps(frame).encode()
        with tempfile.TemporaryDirectory(prefix="presence-schema-") as tmp, socket.socket() as srv:
            fake = os.path.join(tmp, "fake.py")
            text = self.part(r'^const FAKE_READER: &str = r#"(.*?)"#;$')
            for mark in ("LAUNCHES", "HOLD"):
                text = text.replace("@%s@" % mark, os.path.join(tmp, mark))
            with open(fake, "w", encoding="utf-8") as f:
                f.write(text)
            srv.bind(("127.0.0.1", 0))
            srv.listen(1)
            srv.settimeout(30)

            def board():
                conn = srv.accept()[0]
                with conn, conn.makefile("rb") as asked:
                    if asked.read(len(want)) == want:
                        conn.sendall(b"\x94\xc3" + struct.pack(">H", len(payload)) + payload)

            thread = threading.Thread(target=board, daemon=True)
            thread.start()
            p = subprocess.run([sys.executable, "-I", "-B", fake, "--endpoint", "127.0.0.1:%d" % srv.getsockname()[1],
                                "--out", tmp, *args],
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, timeout=60)
            thread.join(30)
            self.assertEqual(p.returncode, 0, p.stdout)
            if "--once" in args:
                return p.stdout
            with open(os.path.join(tmp, "meshtastic.json"), "rb") as f:
                return f.read()

    def test_it_writes_what_the_schema_allows(self):
        rows = json.loads(written({7: full_node(7), 8: node(8)}))["nodes"]
        self.assertEqual(ps.errors(self.output({"nodes": rows})), [])
        info = {k: "x" for k in ps.IDENTIFY["properties"]["my_node_info"]["properties"]}
        info.update(num=7, id="!00000007", pubkey=KEY)
        self.assertEqual(ps.errors(self.output({"my_node_info": info}, "--once"), ps.IDENTIFY), [])

    def test_its_board_sends_no_field_the_schema_lacks(self):
        info = ps.IDENTIFY["properties"]["my_node_info"]["properties"]
        for name, known in (("node_list", {"nodes", *ROW["properties"], *ROW["properties"]["position"]["properties"]}),
                            ("my_node_info", {"my_node_info", *info})):
            keys = set(re.findall(r'"(\w+)":', self.part(r"^fn %s\(\) -> Value \{$(.*?)^\}$" % name)))
            self.assertIn("long_name", keys, name)
            self.assertEqual(keys - known, set(), name)


class ValidatorTests(unittest.TestCase):
    def test_every_rule_can_fail(self):
        row = json.loads(written({7: full_node(7)}))["nodes"][0]

        def doc(**change):
            return {"schema": 1, "nodes": [{k: v for k, v in dict(row, **change).items() if v is not None}]}

        self.assertEqual(ps.errors(json.dumps(doc()).encode()), [])
        for bad, wanted in (
            (b"{nope", "not JSON"),
            (b" " * (ps.FILE["x-maxDocumentBytes"] + 1), "bytes (max"),
            ([], "not object"),
            ({"schema": True, "nodes": []}, "not 1"),
            ({"schema": 1}, "no nodes"),
            ({"schema": 1, "nodes": {}}, "not array"),
            ({"schema": 1, "nodes": [{}] * (mp.MAX_NODES + 1)}, "items (max"),
            ({"schema": 1, "nodes": [row, row]}, "comes twice"),
            (doc(num=8), "is not node number 8"),
            (doc(num=0), "minimum 1"),
            (doc(num=7.0), "not integer"),
            (doc(long_name=None), "no long_name"),
            (doc(long_name="é" * 21), "over 40 bytes"),
            (doc(pubkey=KEY + "\n"), "pubkey"),
            (doc(id="!0000000G"), "is not ^!"),
            (doc(snr=float("nan")), "snr"),
            (doc(rssi=1), "maximum 0"),
            (doc(hops=1), "unknown key 'hops'"),
            (doc(position={"lat": 1.0}), "no lon"),
        ):
            raw = bad if isinstance(bad, bytes) else json.dumps(bad).encode()
            self.assertTrue(any(wanted in e for e in ps.errors(raw)), (wanted, ps.errors(raw)[:3]))

    def test_an_unknown_keyword_is_an_error_not_a_pass(self):
        with self.assertRaises(ValueError):
            list(ps._walk({"type": "string", "minLength": 1}, "x", "$"))


if __name__ == "__main__":
    unittest.main()
