"""What a scenario says: ``ok:`` / ``FAIL:`` / ``SKIPPED`` lines, one verdict at the end, and the repo's result records."""

from __future__ import annotations

import io
import json
import os
import re
import sys
import time
import traceback
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor, as_completed
from typing import Any

from .docker import LabError

Seen = tuple[bool, Any]
"""What a polled function returns: is it so, and what was seen (kept for the report when time runs out)."""


def short(value: Any, limit: int = 600) -> str:
    """One line of evidence."""
    text = value if isinstance(value, str) else json.dumps(value, default=str, ensure_ascii=False)
    text = re.sub(r"\s*\n\s*", " | ", text.strip())
    return text if len(text) <= limit else f"{text[:limit]}… ({len(text)} characters)"


def shows(read: Callable[[], dict[str, Any]], key: str, want: Any = True) -> Callable[[], Seen]:
    """A probe: what ``read`` returns has ``want`` under ``key``."""
    def probe() -> Seen:
        got = read()
        return got.get(key) == want, got
    return probe


class Checks:
    """The checks of one scenario. ``FAIL`` never stops it; ``need`` does, when nothing after could mean anything."""

    class Stop(Exception):
        """A failed ``need``: already reported."""

    def __init__(self, sid: str, out: Any = None, records: str | None = None) -> None:
        self.sid = sid
        self.out = out or sys.stdout
        self.records = records if records is not None else os.environ.get("T111_RESULTS", "")
        self.phase_name = ""
        self.passed = 0
        self.failed: list[str] = []
        self.skipped: list[str] = []

    # -- lines ---------------------------------------------------------------------------------------------------

    def _line(self, text: str) -> None:
        print(text, file=self.out, flush=True)

    def _record(self, status: str, text: str, reason: str = "") -> None:
        if not self.records:
            return
        rec = {"status": status, "text": text, "phase": self.phase_name}
        if reason:
            rec["reason"] = reason
        with open(self.records, "a", encoding="utf-8") as f:
            f.write(json.dumps(rec, ensure_ascii=False) + "\n")

    def phase(self, name: str) -> None:
        """A heading; the checks after it belong to it."""
        self.phase_name = name
        self._line(f"== {name}")

    def note(self, text: str) -> None:
        """Said, not checked: a measurement, a place to look."""
        self._line(f"note: {short(text, 2000)}")

    def ok(self, text: str) -> bool:
        """It holds."""
        self.passed += 1
        self._line(f"ok: {text}")
        self._record("ok", text)
        return True

    def fail(self, text: str, evidence: Any = "") -> bool:
        """It does not, and this is what was there instead."""
        self.failed.append(text)
        self._line(f"FAIL: {text}")
        if evidence not in ("", None):
            self._line(f"note:   {short(evidence, 1500)}")
        self._record("FAIL", text, short(evidence) if evidence not in ("", None) else "")
        return False

    def skip(self, text: str, reason: str) -> None:
        """Not tested here, and why. Never a pass: the closing line counts it."""
        self.skipped.append(text)
        self._line(f"SKIPPED: {text} ({reason})")
        self._record("SKIPPED", text, reason)

    # -- stories -------------------------------------------------------------------------------------------------

    def tell(self, name: str, story: Callable[[Checks], None]) -> Checks:
        """Runs ``story`` to its end, whatever ends it: a failed ``need``, the lab, or the story's own mistake, which is a red
        and stops nobody else."""
        try:
            story(self)
        except Checks.Stop as stop:
            self.note(f"{name} stopped: the rest means nothing without '{stop}'")
        except LabError as e:
            self.fail(f"the lab itself works ({name})", str(e))
        except Exception:
            self.fail(f"{name} runs to its end", "".join(traceback.format_exc().splitlines(True)[-6:]))
        return self

    def beside(self, stories: dict[str, Callable[[Checks], None]]) -> None:
        """Stories that need nothing of each other, all at the same time. The lines of each come in one piece when it is over."""
        pool = ThreadPoolExecutor(len(stories))
        try:
            parts = {}
            for name, story in stories.items():
                out = io.StringIO()
                parts[pool.submit(Checks(self.sid, out, self.records).tell, name, story)] = out
            for done in as_completed(parts):
                part = done.result()
                self.out.write(parts[done].getvalue())
                self.out.flush()
                self.passed += part.passed
                self.failed += part.failed
                self.skipped += part.skipped
        finally:  # when this is stopped it waits for none: their machines go, and what they do there ends with them
            pool.shutdown(wait=False, cancel_futures=True)

    # -- verdicts ------------------------------------------------------------------------------------------------

    def that(self, holds: Any, text: str, evidence: Any = "") -> bool:
        """``holds`` is true."""
        return self.ok(text) if holds else self.fail(text, evidence)

    def equal(self, got: Any, want: Any, text: str) -> bool:
        """``got == want``."""
        return self.ok(text) if got == want else self.fail(text, f"wanted {short(want)}, got {short(got)}")

    def need(self, holds: Any, text: str, evidence: Any = "") -> None:
        """``that``, and the scenario ends here when it fails."""
        if not self.that(holds, text, evidence):
            raise self.Stop(text)

    def until(self, probe: Callable[[], Seen], text: str, deadline: float = 60, every: float = 0.5) -> Any:
        """Polls ``probe`` until it says yes. Out of time is a FAIL with what was seen last. Returns what was seen."""
        end = time.monotonic() + deadline
        while True:
            try:
                good, seen = probe()
            except Exception as e:  # the last look decides, and says what it saw
                good, seen = False, f"{type(e).__name__}: {e}"
            if good:
                self.ok(text)
                return seen
            if time.monotonic() >= end:
                self.fail(text, f"not within {deadline:.0f} s; last seen: {short(seen, 1200)}")
                return seen
            time.sleep(every)

    def stays(self, probe: Callable[[], Seen], text: str, seconds: float, every: float = 0.5) -> bool:
        """``probe`` says yes at every look for ``seconds`` (for "nothing happens"). No answer is no yes."""
        end = time.monotonic() + seconds
        while True:
            try:
                good, seen = probe()
            except Exception as e:
                good, seen = False, f"{type(e).__name__}: {e}"
            if not good:
                return self.fail(text, seen)
            if time.monotonic() >= end:
                return self.ok(text)
            time.sleep(every)

    def control(self, caught: Any, text: str, evidence: Any = "") -> None:
        """A positive control: the check that looks for trouble is shown trouble and must see it. When it does not, the
        check it guards proves nothing, so the scenario stops."""
        self.need(caught, f"control: {text}", evidence)

    def finish(self) -> int:
        """The closing line and the exit status (0 green, 1 red)."""
        if self.failed:
            self._line(f"LAB {self.sid} RED: {len(self.failed)} FAIL")
            return 1
        if not self.passed:
            self._line(f"LAB SKIPPED: {self.sid} checked nothing")
            return 0
        self._line(f"LAB {self.sid} GREEN ({self.passed} ok"
                   + (f", {len(self.skipped)} skipped)" if self.skipped else ")"))
        return 0
