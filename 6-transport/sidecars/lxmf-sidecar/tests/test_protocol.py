"""One protocol transcript, two helpers (spec section 6): ``fixtures/protocol.jsonl`` is replayed against the real
helper (on the fake RNS/LXMF surface) and against node111's ``tests/fake_lxmf_sidecar.py``; each must write the same
reply lines, byte for byte once the ids are bound. A transcript line is one of:

    {"in": {...}} / {"in_raw": "text"}   a line 111d writes
    {"out": {...}}                       the line the helper answers
    {"world": ...}                       what the library or the network does (the fake has no library: skipped)

A string ``@name`` is an id each side picks for itself (an address, a public key, a message hash).
"""
import hashlib
import json
import os
import subprocess
import sys
import unittest

import _support as t
from _support import World, inbound

sc = t.sc

TRANSCRIPT = os.path.join(t.HERE, "fixtures", "protocol.jsonl")
FAKE = os.path.join(t.ROOT, "..", "..", "..", "1-bootstrap", "crates", "node111", "tests", "fake_lxmf_sidecar.py")
HEX_LEN = {"@dest": 32, "@alice": 32, "@bob": 32, "@pubkey": 128}  # every other token is a 32 B message hash


def load():
    with open(TRANSCRIPT, encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def fill(value, ids):
    if isinstance(value, dict):
        return {k: fill(v, ids) for k, v in value.items()}
    if isinstance(value, list):
        return [fill(v, ids) for v in value]
    return ids.get(value, value) if isinstance(value, str) else value


def bind(expected, actual, ids):
    """Bind every ``@name`` not yet known from the same place of the actual line (hex of the right length, no
    value under two names)."""
    if isinstance(expected, str) and expected.startswith("@") and expected not in ids:
        n = HEX_LEN.get(expected, 64)
        if isinstance(actual, str) and len(actual) == n and set(actual) <= set("0123456789abcdef") \
                and actual not in ids.values():
            ids[expected] = actual
    elif isinstance(expected, dict) and isinstance(actual, dict):
        for k in expected:
            bind(expected[k], actual.get(k), ids)


def wire(obj):
    return sc.Emitter.encode(obj).decode("utf-8")


def command_bytes(entry, ids):
    if "in_raw" in entry:
        return entry["in_raw"].encode("utf-8") + b"\n"
    return wire(fill(entry["in"], ids)).encode("utf-8") + b"\n"


class Protocol(unittest.TestCase):
    maxDiff = None

    def test_the_real_helper_writes_the_transcript(self):
        w = World(start=False)
        self.addCleanup(w.close)
        peers, ids, seen = {}, {}, 0
        entries = load()

        def peer(name, announced=False):
            peers[name] = w.fakes.peer(announced)
            ids["@" + name] = peers[name].dest_hash().hex()

        for e in entries:
            if e.get("world") == "peer":
                peer(e["peer"], e["announced"])
        w.helper.attach()
        w.helper.start()
        for at, e in enumerate(entries, 1):
            if "out" in e:
                lines = w.stdout.lines()
                self.assertGreater(len(lines), seen, "transcript line %d: the helper wrote nothing" % at)
                bind(e["out"], json.loads(lines[seen]), ids)
                self.assertEqual(lines[seen], wire(fill(e["out"], ids)), "transcript line %d" % at)
                seen += 1
                continue
            if e.get("world") == "peer":
                continue  # read before the start
            self.assertEqual(len(w.stdout.lines()), seen, "transcript line %d: an unlisted reply before it" % at)
            if "in" in e or "in_raw" in e:
                self.assertEqual(w.helper.handle_line(command_bytes(e, ids)), e.get("in", {}).get("type") != "quit")
            elif e["world"] == "announce":
                w.fakes.announce(peers[e["peer"]], e["name"])
            elif e["world"] == "lib":
                m = w.helper.sends[e["send"]].msgs[-1]
                if e["do"] == "sending":
                    m.lib_set(m.SENDING)
                    w.clock.advance(sc.STATE_TICK_SECS)
                    w.helper.tick()
                elif e["do"] == "deliver":
                    m.lib_deliver()
                else:
                    m.lib_fail({"fail": m.FAILED, "reject": m.REJECTED, "cancel": m.CANCELLED}[e["do"]])
            elif e["world"] == "inbound":
                ids[e["hash"]] = hashlib.sha256(e["hash"].encode("utf-8")).hexdigest()
                reason = {None: None, "source_unknown": t.FakeMessage.SOURCE_UNKNOWN}[e.get("reason")]
                fields = {int(k): v for k, v in e.get("fields", {}).items()}
                w.router.delivery_cb(inbound(w, peers[e["peer"]], e["content"].encode("utf-8"), fields=fields,
                                             signed=e["signed"], reason=reason, h=bytes.fromhex(ids[e["hash"]])))
            elif e["world"] == "link":
                w.fakes.transport.interfaces[0].online = e["online"]
                w.clock.advance(sc.LINK_POLL_SECS)
                w.helper.tick()
        self.assertEqual(len(w.stdout.lines()), seen, "the helper wrote more than the transcript")

    def test_the_cargo_fake_writes_the_transcript(self):
        entries = load()
        # The fake's ids are whatever its scenario says: fixed stand-ins of the right length.
        tokens = set()
        for e in entries:
            tokens.update(tok for tok in json.dumps(e).split('"') if tok.startswith("@"))
        ids = {tok: hashlib.sha512(tok.encode("utf-8")).hexdigest()[:HEX_LEN.get(tok, 64)] for tok in tokens}
        steps, sends, expected, stdin = [], {}, [], b""
        for e in entries:
            if "in" in e:
                cmd = e["in"]
                step = {"expect": cmd["type"]}
                if cmd["type"] == "send":
                    step["as"] = sends[cmd["id"]] = cmd["id"]
                steps.append(step)
            if "in" in e or "in_raw" in e:
                stdin += command_bytes(e, ids)
            if "out" not in e:
                continue
            out = fill(e["out"], ids)
            expected.append(wire(out))
            # The fake builds `state` and `heard` lines itself: use those steps, never a verbatim emit.
            if out["type"] == "state":
                spec = {k: v for k, v in out.items() if k not in ("type", "id")}
                steps.append({"state": dict(spec, ref=sends[out["id"]])})
            elif out["type"] == "heard":
                ref = next(c["in"]["id"] for c in entries if c.get("in", {}).get("to") == e["out"]["dest"])
                steps.append({"heard_of": ref, "name": out["name"]})
            else:
                steps.append({"emit": out})
        # `expect quit` ends the fake at once, as the helper ends on quit.
        with t.tempfile.TemporaryDirectory(prefix="lxmf-sidecar-parity-") as tmp:
            scenario, record = os.path.join(tmp, "scenario.json"), os.path.join(tmp, "record")
            with open(scenario, "w", encoding="utf-8") as f:
                json.dump({"runs": [steps]}, f)
            p = subprocess.run([sys.executable, "-I", "-B", FAKE, scenario, record], input=stdin,
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=30)
            self.assertEqual(p.returncode, 0, p.stderr.decode("utf-8", "replace"))
            self.assertEqual(p.stdout.decode("utf-8").split("\n")[:-1], expected)
            with open(record, "rb") as f:
                self.assertEqual(f.read(), stdin)  # every command reached it, byte for byte


if __name__ == "__main__":
    unittest.main()
