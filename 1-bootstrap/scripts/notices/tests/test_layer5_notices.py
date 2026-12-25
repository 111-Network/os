#!/usr/bin/env python3
"""Tests for the hand-list paths of gen-notices.py (Go closure, Python venv lock, pins, JS packages without a license file).

Hermetic: every test works on a COPY of the real inputs in a temp tree laid out like os/, so
nothing here touches the real notices. No network, no cargo, no pnpm, no go.

  python3 -I -m unittest discover -s 1-bootstrap/scripts/notices/tests      (from os/)
"""
import contextlib
import importlib.util
import io
import json
import os
import re
import shutil
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPTS = os.path.dirname(os.path.dirname(HERE))          # os/1-bootstrap/scripts
OS_DIR = os.path.dirname(os.path.dirname(SCRIPTS))        # os/
PRESENCE = os.path.join("5-messaging", "sidecars", "meshtastic-presence")
COMPONENTS = "1-bootstrap/crates/node111/assets/components"


def copy_tree(dst):
    """A minimal os/ tree holding only the Layer 5 inputs."""
    for rel in ("1-bootstrap/scripts/gen-notices.py", "1-bootstrap/scripts/meshmud-build.sh",
                "1-bootstrap/scripts/meshtastic-web-build.sh",
                PRESENCE + "/meshtastic-presence-lock.txt", PRESENCE + "/LICENSE"):
        os.makedirs(os.path.dirname(os.path.join(dst, rel)), exist_ok=True)
        shutil.copy(os.path.join(OS_DIR, rel), os.path.join(dst, rel))
    shutil.copytree(os.path.join(SCRIPTS, "notices"), os.path.join(dst, "1-bootstrap/scripts/notices"),
                    ignore=shutil.ignore_patterns("tests", "__pycache__"))
    # Layer 6: the optional components' declarations (their per-target pins) and locks
    os.makedirs(os.path.join(dst, COMPONENTS), exist_ok=True)
    for n in os.listdir(os.path.join(OS_DIR, COMPONENTS)):
        if n.endswith((".toml", ".lock.txt")):
            shutil.copy(os.path.join(OS_DIR, COMPONENTS, n), os.path.join(dst, COMPONENTS, n))


def load(dst):
    spec = importlib.util.spec_from_file_location("gn_under_test", os.path.join(dst, "1-bootstrap/scripts/gen-notices.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = self.tmp.name
        copy_tree(self.root)
        self.gn = load(self.root)

    def tearDown(self):
        self.tmp.cleanup()

    def path(self, rel):
        return os.path.join(self.root, rel)

    def edit(self, rel, fn):
        p = self.path(rel)
        with open(p, encoding="utf-8") as f:
            text = f.read()
        new = fn(text)
        self.assertNotEqual(new, text, "the edit changed nothing")
        with open(p, "w", encoding="utf-8") as f:
            f.write(new)

    def dies(self, fn, *needles):
        err = io.StringIO()
        with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as cm:
            fn()
        self.assertEqual(cm.exception.code, 1)
        for n in needles:
            self.assertIn(n, err.getvalue())
        return err.getvalue()


class GoClosureTests(Base):
    LIC = "1-bootstrap/scripts/notices/go-licenses.txt"
    MOD = "1-bootstrap/scripts/notices/meshmud-v1.0.0.go.mod"

    def test_the_real_inputs_are_consistent(self):
        go = self.gn.collect_go()
        self.assertEqual(len(go["closure"]), 14)
        self.assertEqual(go["main"][0], "github.com/Rikonardo/meshmud")
        self.assertEqual(go["std"][0], "std")
        self.assertEqual(go["pins"]["MESHMUD_TAG"], "v1.0.0")

    def test_a_module_without_a_license_row_is_refused(self):
        self.edit(self.LIC, lambda t: re.sub(r"(?m)^github\.com/samber/lo \|.*\n", "", t))
        self.dies(self.gn.collect_go, "github.com/samber/lo", "no row")

    def test_a_version_bump_in_go_mod_without_the_license_row_is_refused(self):
        self.edit(self.MOD, lambda t: t.replace("github.com/samber/lo v1.53.0", "github.com/samber/lo v1.54.0"))
        self.dies(self.gn.collect_go, "github.com/samber/lo v1.54.0")

    def test_a_stale_license_row_is_refused(self):
        self.edit(self.LIC, lambda t: t + "github.com/example/gone | v0.1.0 | MIT | Copyright (c) X | https://example.invalid\n")
        self.dies(self.gn.collect_go, "github.com/example/gone")

    def test_missing_go_sum_hash_is_refused(self):
        self.edit("1-bootstrap/scripts/notices/meshmud-v1.0.0.go.sum",
                  lambda t: "".join(l for l in t.splitlines(True) if not l.startswith("github.com/samber/lo v1.53.0 h1:")))
        self.dies(self.gn.collect_go, "go.sum", "github.com/samber/lo")

    def test_malformed_row_is_refused(self):
        self.edit(self.LIC, lambda t: t + "github.com/example/short | v1.0.0 | MIT\n")
        self.dies(self.gn.collect_go, "expected 5 non-empty columns")

    def test_go_mod_parsing(self):
        parse = self.gn.parse_go_mod
        self.assertEqual(parse("module m\n\ngo 1.24\n\nrequire a/b v1.0.0\nrequire (\n\tc/d v2.0.0 // indirect\n\te/f v3.0.0\n)\n"),
                         [("a/b", "v1.0.0", False), ("c/d", "v2.0.0", True), ("e/f", "v3.0.0", False)])
        self.dies(lambda: parse("module m\nreplace a => b v1\n"), "replace")
        self.dies(lambda: parse("module m\nrequire (\n a v1\n"), "unterminated")
        self.dies(lambda: parse("module m\nrequire (\n a\n)\n"), "cannot read")

    def test_unknown_license_id_needs_a_text(self):
        self.dies(lambda: self.gn.check_license_ids([("x", "1", "WTFPL", "c", "r")], "list", {"MIT"}), "WTFPL")
        self.gn.check_license_ids([("x", "1", "MIT OR Apache-2.0", "c", "r")], "list", {"MIT", "Apache-2.0"})


class PythonLockTests(Base):
    LIC = "1-bootstrap/scripts/notices/python-licenses.txt"
    LOCK = PRESENCE + "/meshtastic-presence-lock.txt"

    def test_the_real_inputs_are_consistent(self):
        py = self.gn.collect_python()
        self.assertEqual(len(py["rows"]), 16)
        self.assertEqual(py["lock"]["meshtastic"][0], "2.7.11")
        self.assertIn("python_full_version", py["lock"]["async-timeout"][1])

    def test_a_locked_package_without_a_row_is_refused(self):
        self.edit(self.LIC, lambda t: re.sub(r"(?m)^tabulate \|.*\n", "", t))
        self.dies(self.gn.collect_python, "tabulate", "no row")

    def test_a_version_bump_in_the_lock_is_refused(self):
        self.edit(self.LOCK, lambda t: t.replace("tabulate==0.9.0", "tabulate==0.9.1"))
        self.dies(self.gn.collect_python, "tabulate==0.9.1", "says 0.9.0")

    def test_a_stale_row_is_refused(self):
        self.edit(self.LIC, lambda t: t + "leftpad | 1.0 | MIT | Copyright (c) X | https://example.invalid\n")
        self.dies(self.gn.collect_python, "leftpad", "not in the lock")

    def test_a_new_locked_package_is_refused_until_it_has_a_row(self):
        self.edit(self.LOCK, lambda t: t + "\nnewpkg==1.0 \\\n    --hash=sha256:" + "a" * 64 + "\n")
        self.dies(self.gn.collect_python, "newpkg==1.0")

    def test_name_normalisation(self):
        self.edit(self.LIC, lambda t: t.replace("typing-extensions |", "Typing_Extensions |"))
        self.gn.collect_python()

    def test_lock_parser(self):
        lock = self.gn.parse_lock("# c\nfoo-bar==1.0 ; python_version < '3.11' \\\n    --hash=sha256:" + "b" * 64 + "\nBaz==2 \\\n    --hash=sha256:" + "c" * 64 + "\n")
        self.assertEqual(lock, {"foo-bar": ("1.0", "python_version < '3.11'"), "baz": ("2", None)})


class PinTests(Base):
    def test_pins_are_read_from_the_scripts(self):
        mp = self.gn.meshmud_pins()
        self.assertRegex(mp["MESHMUD_COMMIT"], r"^[0-9a-f]{40}$")
        self.assertRegex(mp["MESHMUD_TARBALL_SHA256"], r"^[0-9a-f]{64}$")
        wp = self.gn.web_pins()
        self.assertRegex(wp["WEB_COMMIT"], r"^[0-9a-f]{40}$")
        self.assertRegex(wp["WEB_ASSET_SHA256"], r"^[0-9a-f]{64}$")
        self.assertRegex(wp["WEB_TREE_SHA256"], r"^[0-9a-f]{64}$")

    def test_a_missing_pin_is_refused(self):
        self.edit("1-bootstrap/scripts/meshmud-build.sh", lambda t: re.sub(r'(?m)^MESHMUD_COMMIT=.*\n', "", t))
        self.dies(self.gn.meshmud_pins, "MESHMUD_COMMIT")

    def test_changing_a_pin_changes_its_digest_and_other_script_edits_do_not(self):
        before = self.gn.pins_digest(self.gn.meshmud_pins())
        self.edit("1-bootstrap/scripts/meshmud-build.sh", lambda t: t.replace("# CI ONLY.", "# CI ONLY (edited comment)."))
        self.assertEqual(self.gn.pins_digest(self.gn.meshmud_pins()), before)
        self.edit("1-bootstrap/scripts/meshmud-build.sh", lambda t: t.replace('MESHMUD_TAG="v1.0.0"', 'MESHMUD_TAG="v1.0.1"'))
        self.assertNotEqual(self.gn.pins_digest(self.gn.meshmud_pins()), before)

    def test_input_records_cover_every_layer5_input(self):
        labels = [rel for _h, rel in self.gn.input_records()]
        for needed in ("1-bootstrap/scripts/meshmud-build.sh#pins", "1-bootstrap/scripts/meshtastic-web-build.sh#pins",
                       "1-bootstrap/scripts/notices/meshmud-v1.0.0.go.mod", "1-bootstrap/scripts/notices/meshmud-v1.0.0.go.sum",
                       "1-bootstrap/scripts/notices/go-licenses.txt", "1-bootstrap/scripts/notices/python-licenses.txt",
                       PRESENCE + "/meshtastic-presence-lock.txt", PRESENCE + "/LICENSE"):
            self.assertIn(needed, labels)


class ComponentPinTests(Base):
    """6-transport/README.md §15: `--check` hashes every component pin (C5 review F6)."""

    def setUp(self):
        super().setUp()
        # the lockfiles are inputs too: copied so the whole block can be current
        for rel in self.gn.LOCKFILES:
            os.makedirs(os.path.dirname(self.path(rel)), exist_ok=True)
            shutil.copy(os.path.join(OS_DIR, rel), self.path(rel))

    def notices(self):
        """A notices file holding only the inputs block, as the generator writes it."""
        recs = "\n".join(f"{h}  {rel}" for h, rel in self.gn.input_records())
        with open(self.path("THIRD-PARTY-NOTICES.md"), "w", encoding="utf-8") as f:
            f.write(f"Inputs at generation time (SHA-256):\n\n```\n{recs}\n```\n")
        return self.path("THIRD-PARTY-NOTICES.md")

    def check(self, out):
        with contextlib.redirect_stdout(io.StringIO()):
            self.gn.check(out)

    def test_every_component_declaration_is_a_recorded_input(self):
        labels = [rel for _h, rel in self.gn.input_records()]
        names = sorted(n for n in os.listdir(self.path(COMPONENTS)) if n.endswith(".toml"))
        self.assertIn("deltachat.toml", names)
        self.assertIn("madmail.toml", names)
        for n in names:
            self.assertIn(f"{COMPONENTS}/{n}", labels)
        # §15 (FB1 item 3): the LXMF helper's pip lock is an input too
        self.assertIn(f"{COMPONENTS}/lxmf.lock.txt", labels)

    def test_fb1_a_one_byte_change_to_the_lxmf_lock_makes_check_stale(self):
        out = self.notices()
        self.check(out)
        rel = f"{COMPONENTS}/lxmf.lock.txt"
        self.edit(rel, lambda t: re.sub(r'(--hash=sha256:[0-9a-f]{63})([0-9a-f])',
                                        lambda m: m.group(1) + ("0" if m.group(2) != "0" else "1"), t, count=1))
        self.dies(lambda: self.check(out), f"{rel}: changed")

    def test_f6_a_one_byte_change_to_a_pin_makes_check_stale(self):
        out = self.notices()
        self.check(out)
        rel = f"{COMPONENTS}/madmail.toml"
        self.edit(rel, lambda t: re.sub(r'(sha256 = "[0-9a-f]{63})([0-9a-f])"',
                                        lambda m: m.group(1) + ("0" if m.group(2) != "0" else "1") + '"', t, count=1))
        self.dies(lambda: self.check(out), f"{rel}: changed")

    def test_a_removed_or_added_declaration_makes_check_stale(self):
        out = self.notices()
        os.remove(self.path(f"{COMPONENTS}/simplex.toml"))
        self.dies(lambda: self.check(out), f"{COMPONENTS}/simplex.toml: recorded but no longer an input")
        out = self.notices()
        with open(self.path(f"{COMPONENTS}/extra.toml"), "w", encoding="utf-8") as f:
            f.write('id = "extra"\n')
        self.dies(lambda: self.check(out), f"{COMPONENTS}/extra.toml: not recorded")


class JsListTests(Base):
    """A dashboard package without a license file takes its copyright line from notices/js-licenses.txt."""

    ROWS = "1-bootstrap/scripts/notices/js-licenses.txt"

    def install(self, licensed=()):
        """Stand in for `pnpm licenses list`: each listed package as an empty installed directory."""
        rows = self.gn.read_rows(self.path(self.ROWS), 6)
        data = {}
        for name, ver, lic in [r[:3] for r in rows] + [("unl", "1.0.0", "Unlicense")]:
            d = self.path("installed/" + name)
            os.makedirs(d, exist_ok=True)
            with open(os.path.join(d, "package.json"), "w", encoding="utf-8") as f:
                f.write("{}")
            if name in licensed:
                with open(os.path.join(d, "LICENSE"), "w", encoding="utf-8") as f:
                    f.write("Copyright (c) 2000 Someone\n")
            data.setdefault(lic, []).append({"name": name, "versions": [ver], "paths": [d]})
        self.gn.run = lambda cmd, cwd: json.dumps(data)
        return rows

    def test_the_listed_line_and_its_source_are_printed(self):
        rows = self.install()
        out = {r[1]: r[4] for r in self.gn.collect_js()}
        for name, _ver, _lic, cp, source, _also in rows:
            self.assertTrue(out[name].startswith(cp), out[name])
            self.assertIn(source, out[name])
            self.assertRegex(source, r"/blob/[0-9a-f]{40}/")
        self.assertEqual(out["unl"], "none in package; license from package.json")
        self.assertIn("pmtiles", out)
        self.assertIn("@protomaps/basemaps", out)

    def test_a_missing_row_and_a_stale_row_die(self):
        self.install()
        self.edit(self.ROWS, lambda t: re.sub(r"(?m)^pmtiles \| 3\.2\.1", "pmtiles | 0.0.0", t))
        self.dies(self.gn.collect_js, "pmtiles 3.2.1 (BSD-3-Clause) publishes no license file", "pmtiles 0.0.0 is listed but not installed")

    def test_a_package_that_now_ships_its_license_needs_no_row(self):
        self.install(licensed=("pmtiles",))
        self.dies(self.gn.collect_js, "pmtiles 3.2.1 now ships a copyright line")

    def test_the_tile_schema_notice_is_printed_with_basemaps(self):
        self.install()
        out = {r[1]: r[4] for r in self.gn.collect_js()}
        for line in ("Copyright (c) 2015-2018 Mapzen", "Copyright (c) 2019 Linux Foundation"):
            self.assertIn(line, out["@protomaps/basemaps"])
        self.assertNotIn("Also", out["pmtiles"])

    def test_a_row_of_another_license_dies(self):
        self.install()
        self.edit(self.ROWS, lambda t: t.replace("pmtiles | 3.2.1 | BSD-3-Clause", "pmtiles | 3.2.1 | MIT"))
        self.dies(self.gn.collect_js, "pmtiles 3.2.1 declares BSD-3-Clause, its row says MIT")

    def test_a_row_without_a_copyright_line_or_a_pinned_source_dies(self):
        self.install()
        self.edit(self.ROWS, lambda t: t.replace("| Copyright 2021 Protomaps LLC |", "| Protomaps |")
                  .replace("/blob/3ea8293a28131c3dc63f1bb20827bdb8a76df06f/", "/blob/main/"))
        self.dies(self.gn.collect_js, "pmtiles 3.2.1: the copyright column must start with 'Copyright'",
                  "@protomaps/basemaps 5.7.2: the source must be a file at a full commit hash")

    def one(self, lic, files=(), dirs=()):
        d = self.path("installed/x")
        os.makedirs(d)
        for name in dirs:
            os.makedirs(os.path.join(d, name))
        for name, text in [("package.json", "{}"), *files]:
            with open(os.path.join(d, name), "w", encoding="utf-8") as f:
                f.write(text)
        self.edit(self.ROWS, lambda t: re.sub(r"(?m)^[^#\n].*\n?", "", t))
        self.gn.run = lambda cmd, cwd: json.dumps({lic: [{"name": "x", "versions": ["1.0.0"], "paths": [d]}]})
        return self.gn.collect_js

    def test_a_directory_named_like_a_license_is_not_a_license_file(self):
        self.dies(self.one("Apache-2.0", dirs=("licenses",)), "x 1.0.0 (Apache-2.0) publishes no license file")

    def test_a_license_file_without_a_copyright_line_still_needs_a_row(self):
        self.dies(self.one("MIT", files=[("notice.d.ts", "export {};\n")]),
                  "x 1.0.0 (MIT) publishes no copyright line in its license file")

    def test_the_list_is_an_input_of_check(self):
        self.assertIn(self.ROWS, [rel for _h, rel in self.gn.input_records()])


if __name__ == "__main__":
    unittest.main()
