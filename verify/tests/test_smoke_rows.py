"""The shell pieces rows N4, N8 and N9 added to S1 (``4-interface/verify/smoke.sh``) and G1
(``6-transport/verify/bridge.sh``), run here on their own: the functions are cut out of the harnesses and driven with
fake logs and trees, so no daemon, namespace or build is needed."""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

from t111 import adapters

ROOT = Path(__file__).resolve().parents[2]
SMOKE = (ROOT / "4-interface/verify/smoke.sh").read_text(encoding="utf-8")
BRIDGE = (ROOT / "6-transport/verify/bridge.sh").read_text(encoding="utf-8")


def shell_function(text: str, name: str) -> str:
    m = re.search(rf"^{name}\(\) \{{.*?^\}}\n", text, re.M | re.S)
    if m is None:
        raise AssertionError(f"no shell function {name}")
    return m.group(0)


class Shell(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="t111-rows."))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.results = self.tmp / "results.jsonl"

    def bash(self, script: str) -> subprocess.CompletedProcess[str]:
        head = f"""set -euo pipefail
export T111_RESULTS={self.results}
. {ROOT}/verify/lib/result.sh
OKS=0; FAILS=0; T111_PHASE='3. scratch node root'
ok() {{ printf 'ok: %s\\n' "$*"; t111_result ok "$*"; }}
fail() {{ printf 'FAIL: %s\\n' "$*"; t111_result FAIL "$*"; }}
note() {{ printf 'note: %s\\n' "$*"; }}
phase() {{ T111_PHASE=$*; printf '== %s\\n' "$*"; }}
"""
        return subprocess.run(["bash", "-c", head + script], capture_output=True, text=True, timeout=120)

    def records(self) -> list[dict]:
        if not self.results.exists():
            return []
        return [json.loads(line) for line in self.results.read_text().splitlines()]


class G7Records(Shell):
    def g7(self, root: str, pid: int, rss: int, extra: str = "") -> list[dict]:
        log = self.tmp / "g7.log"
        log.write_text(
            f"ok: no {root}/components\n"
            f"ok: baseline process 111-agent (pid {pid})\n"
            f"ok: baseline process llama-server (pid {pid + 1})\n"
            f"ok: listener 11180 (pid {pid}) is in the baseline\n"
            f"ok: listener 80 (pid {pid}) is in the baseline\n"
            f"note: RSS 111d: {rss} kB\n"
            f"note: RSS llama-server (pid {pid + 1}): 18000 kB\n"
            f"note: UDP ports bound under 111d (recorded): none\n{extra}G7 GREEN\n")
        self.results.unlink(missing_ok=True)
        run = self.bash(shell_function(SMOKE, "g7_records") + f"g7_records {log}\n")
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertNotRegex(run.stdout, r"(?m)^ok: (no /|listener |baseline )")
        return self.records()

    def test_ids_are_the_same_between_runs_and_rss_is_recorded(self) -> None:
        a = self.g7("/tmp/111-smoke.ab3def/root", 100, 50760)
        b = self.g7("/tmp/111-smoke.qwerty/root", 900, 90000)
        ids = [adapters.desc_slug(r["text"]) for r in a]
        self.assertEqual(ids, [adapters.desc_slug(r["text"]) for r in b])
        self.assertIn("g7-listeners-p80-p11180", ids)
        self.assertIn("g7-baseline-processes-111-agent-llama-server", ids)
        self.assertIn("111d: 50760 kB", a[-1]["reason"])
        self.assertIn("111d: 90000 kB", b[-1]["reason"])
        self.assertNotIn("pid", b[-1]["reason"])

    def test_a_fail_line_is_a_fail_record(self) -> None:
        recs = self.g7("/r", 1, 2, extra="FAIL: listener 4444 (pid 1: x) is not in the Layer 5 baseline\n")
        self.assertEqual([r["status"] for r in recs if "4444" in r["text"]], ["FAIL"])

    def test_the_inner_run_has_the_function(self) -> None:
        # the namespace run (--inner) is dispatched part way down: a function below that is unknown to it
        self.assertLess(SMOKE.index("\ng7_records() {"), SMOKE.index("\n  --inner)"))

    def test_smoke_runs_g7_without_the_runner_file(self) -> None:
        self.assertRegex(SMOKE, r"REQUIRE_G7=1 [^\n]*T111_RESULTS=''")


class PayloadTarball(Shell):
    def pack(self, boot: Path) -> subprocess.CompletedProcess[str]:
        stage, rel = self.tmp / "root.pack", self.tmp / "rel"
        for path in ("share/kb", "bin"):
            (stage / path).mkdir(parents=True, exist_ok=True)
        (stage / "share/kb/a.md").write_text("a\n")
        (stage / "bin/111-agent").write_text("agent\n")
        (rel / "bin").mkdir(parents=True, exist_ok=True)
        (self.tmp / "logs").mkdir(exist_ok=True)
        return self.bash(f"BOOT={boot}; VER=2026.10.13; LOGS={self.tmp}/logs\n" + shell_function(SMOKE, "pack_payload") +
                         f"pack_payload {stage} {rel}\necho \"phase after: $T111_PHASE\"\n")

    def test_listed_by_the_checklist_packed_with_the_agent_in_its_own_phase(self) -> None:
        run = self.pack(ROOT / "1-bootstrap")
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertIn("phase after: 3. scratch node root", run.stdout)
        listing = (self.tmp / "rel/share/payload.manifest").read_text()
        self.assertIn("  bin/111-agent\n", listing)
        self.assertIn("  share/kb/a.md\n", listing)
        self.assertFalse((self.tmp / "rel/bin/111-agent").is_symlink())
        (record,) = self.records()
        self.assertTrue(record["phase"].startswith("3p."), record)

    def boot(self, listing: str, generator: str) -> Path:
        boot = self.tmp / "boot"
        (boot / "docs").mkdir(parents=True)
        (boot / "manifest").mkdir()
        (boot / "docs/release-checklist.md").write_text(
            f"Write the listing from the payload tree:\n\n```sh\n{listing}\n```\n")
        (boot / "manifest/gen-manifest.py").write_text(generator)
        return boot

    GOOD_LISTING = ("find bin share panels -type f -print0 | xargs -0 sha256sum > payload.manifest.tmp \\\n"
                    "  && mv payload.manifest.tmp share/payload.manifest")

    def test_a_generator_warning_is_a_refusal(self) -> None:
        run = self.pack(self.boot(self.GOOD_LISTING,
                                  "import sys\nprint('gen-manifest: warning: unreadable', file=sys.stderr)\n"))
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("FAIL: root: gen-manifest.py refuses the payload", run.stdout)

    def test_a_broken_checklist_command_fails(self) -> None:
        run = self.pack(self.boot("find nowhere -type f | xargs sha256sum > payload.manifest.tmp \\\n"
                                  "  && mv payload.manifest.tmp share/payload.manifest", ""))
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("FAIL: root: the release checklist's listing command", run.stdout)


class Phases(unittest.TestCase):
    def test_the_payload_phase_is_the_kb_payload_seam(self) -> None:
        checks = tomllib.loads((ROOT / "verify/checks.toml").read_text(encoding="utf-8"))["check"]
        for cid in ("l4.smoke", "l4.smoke3"):
            (check,) = [c for c in checks if c["id"] == cid]
            self.assertEqual(check["phases"].get("3p"), ["L0-L1:kb-payload"], cid)


class BridgeAgent(Shell):
    def test_a_missing_agent_binary_skips_only_13b(self) -> None:
        m = re.search(r"^# A's agent is the real one.*?(?=^# mesh111 store tests)", BRIDGE, re.M | re.S)
        assert m is not None
        run = self.bash(f"G1_SKIP_BUILD=1; OS={self.tmp}; CARGO_TARGET_DIR={self.tmp}\n"
                        "skip_or_fail() { echo WHOLE GATE SKIPPED; exit 0; }\n" + m.group(0) +
                        'echo "agent=[$BINAGENT]"\n')
        self.assertIn("agent=[]", run.stdout, run.stdout + run.stderr)
        self.assertNotIn("WHOLE GATE", run.stdout)

    def test_13b_without_an_agent_is_skipped_or_required(self) -> None:
        fn = shell_function(BRIDGE, "no_agent")
        self.assertEqual(self.bash(fn + "no_agent\n").returncode, 0)
        self.assertEqual([r["status"] for r in self.records()], ["SKIPPED"])
        self.results.unlink()
        self.bash(fn + "REQUIRE_G1=1\nno_agent\n")
        self.assertEqual([r["status"] for r in self.records()], ["FAIL"])

    def test_the_product_id_stub_joins_only_in_13b(self) -> None:
        heredocs = re.findall(r"g1-scenario\.json\" <<EOF\n(.*?)^EOF", BRIDGE, re.M | re.S)
        self.assertEqual(len(heredocs), 2)
        self.assertFalse(any("SX_SPEC" in h or "simplex" in h for h in heredocs))
        scenario = self.tmp / "s.json"
        scenario.write_text('{"node": "a", "stubs": [{"id": "stub-app"}]}')
        spec = re.search(r"^SX_SPEC=.*$", BRIDGE, re.M)
        assert spec is not None
        run = self.bash(spec.group(0) + "\n" + shell_function(BRIDGE, "add_simplex_stub") +
                        f"add_simplex_stub {scenario}\n")
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual([s["id"] for s in json.loads(scenario.read_text())["stubs"]], ["stub-app", "app:simplex"])
        body = shell_function(BRIDGE, "agent_tools")
        self.assertLess(body.index("stop_node A"), body.index("add_simplex_stub"))
        self.assertLess(body.index("add_simplex_stub"), body.index("start_node A"))


if __name__ == "__main__":
    unittest.main()
