"""The ``cross-layer`` job of ci.yml (test system options.md §3 F6): its result step, run as written, and what it installs."""

from __future__ import annotations

import json
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def job() -> str:
    text = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    return text[text.index("\n  cross-layer:\n"):]


def result_step(records: list[dict] | None, last: str = "VERIFY GREEN") -> subprocess.CompletedProcess:
    """The job's inline script over a made-up run directory."""
    script = textwrap.dedent(re.search(r"<<'PY'\n(.*?)\n +PY\n", job(), re.S).group(1))
    with tempfile.TemporaryDirectory() as tmp:
        if records is not None:
            run = Path(tmp, "run-1")
            run.mkdir()
            (run / "results.jsonl").write_text("".join(json.dumps(r) + "\n" for r in records), encoding="utf-8")
            (run / "summary.txt").write_text(last + "\n", encoding="utf-8")
        return subprocess.run([sys.executable, "-I", "-B", "-", tmp], input=script, capture_output=True, text=True,
                              timeout=60)


def check(status: str, reason: str | None = None) -> dict:
    return {"kind": "check", "id": "l1.shim", "status": status, "reason": reason}


class ResultStep(unittest.TestCase):
    def test_green_run_passes(self):
        self.assertEqual(result_step([check("PASS")]).returncode, 0)

    def test_no_file_a_fail_and_an_unfinished_run_are_red(self):
        for done in (result_step(None), result_step([check("FAIL", "exit 1")]), result_step([check("PASS")], "")):
            self.assertEqual(done.returncode, 1, done.stderr)

    def test_a_check_skipped_for_a_missing_tool_is_red(self):
        done = result_step([check("PASS"), check("SKIPPED", "needs busybox (missing)")],
                           "VERIFY GREEN (1 SKIPPED — not a full run)")
        self.assertEqual(done.returncode, 1, done.stdout)
        self.assertIn("needs busybox (missing)", done.stderr)

    def test_any_other_skip_is_a_warning(self):
        done = result_step([check("PASS"), check("SKIPPED", "known: fails as root")],
                           "VERIFY GREEN (1 SKIPPED — not a full run)")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("::warning::SKIPPED 'l1.shim'", done.stdout)


class Setup(unittest.TestCase):
    def test_the_packages_the_fast_tier_imports_are_installed(self):
        install = re.search(r"pip install (.*)", job()).group(1)
        for package in ("pyyaml==", "cryptography=="):  # build.py; 2-identity/test-vectors/crosscheck.py
            self.assertIn(package, install)

    def test_the_crate_sources_are_cached(self):
        self.assertRegex(job(), r"(?s)Swatinem/rust-cache@v2\s+with:\s+workspaces: 1-bootstrap.*cargo fetch")

    def test_the_readme_promises_only_the_logs_the_artifact_holds(self):
        # the engine deletes a green check's scratch, out.log included, unless the run passes --keep
        if "--keep" not in job():
            readme = (ROOT / "verify/README.md").read_text(encoding="utf-8")
            self.assertIn("the `out.log` of each check that failed", readme)


if __name__ == "__main__":
    unittest.main()
