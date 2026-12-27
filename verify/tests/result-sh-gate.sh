#!/usr/bin/env bash
# verify/tests/result-sh-gate.sh — the shared emitter (verify/lib/result.sh; test system options.md §2 F3 phase 2,
# row X6). Hermetic: the `ok`/`fail`/`phase` definitions of the four harness files are loaded on their own (the two
# sourceable libraries whole, the two harnesses by their function blocks) and run with and without T111_RESULTS:
#   - unset: the text output is the expected bytes and nothing is written;
#   - set: the same bytes, and one JSON line per ok/fail with the status, the phase and the description;
#   - the runner's own adapter reads log + file back as one record per result (no duplicate from a hostile text);
#   - a results file that cannot be written changes nothing, under `set -e` too.
# the calls file and the expected bytes are literal text
# shellcheck disable=SC2015,SC2016
set -u

HERE=$(cd "$(dirname "$0")" && pwd)
OS=$(cd "$HERE/../.." && pwd)
unset T111_RESULTS # this gate's own run under the runner writes nothing into its file
T=$(mktemp -d "${TMPDIR:-/tmp}/111-result-gate.XXXXXX") || exit 1
trap 'rm -rf "${T:?}"' EXIT
FAILS_GATE=0
pass() { printf 'result-gate: ok: %s\n' "$*"; }
bad() {
  printf 'result-gate: FAIL: %s\n' "$*" >&2
  FAILS_GATE=$((FAILS_GATE + 1))
}

# the definitions of one harness file, as a sourceable snippet
load() { # FILE
  case $1 in
    */lib.sh | */node.sh) printf '. %q\n' "$OS/$1" ;;
    *)
      printf '. %q\nFAILS=0\nOKS=0\nT111_PHASE=\nelapsed() { echo 0.0; }\n' "$OS/verify/lib/result.sh"
      sed -n '/^ok() {$/,/^}$/p;/^fail() {$/,/^}$/p;/^phase() {$/,/^}$/p' "$OS/$1"
      ;;
  esac
}

# the calls every file gets: a phase, a plain ok, and hostile descriptions
cat >"$T/calls.sh" <<'EOF'
elapsed() { echo 0.0; }
if declare -F phase >/dev/null; then phase "4. a phase"; else printf '\n== 4. a phase\n'; fi
ok 'plain description'
ok 'quotes " and \ backslash $(x) `y` %s ü'
fail "$(printf 'two\tcells  [HTTP 500: a\001b]  \nsecond line')"
fail "$(printf 'overwritten\rthe last text  ')"
printf 'counts %s\n' "$FAILS"
EOF

for f in 4-interface/verify/smoke.sh 4-interface/verify/panel-lint.sh 6-transport/verify/lib.sh 6-transport/verify/spine/node.sh; do
  name=${f//\//-}
  { echo 'set -eu'; load "$f"; cat "$T/calls.sh"; } >"$T/$name"
  : >"$T/$name.out"
  (cd "$T" && bash "$T/$name") >"$T/$name.plain" 2>&1 || bad "$f: the calls exit $? with T111_RESULTS unset"
  (cd "$T" && T111_RESULTS=$T/$name.jsonl bash "$T/$name") >"$T/$name.set" 2>&1 || bad "$f: the calls exit $? with T111_RESULTS set"
  printf '\n== 4. a phase%s\nok: plain description\nok: quotes " and \\ backslash $(x) `y` %%s ü\nFAIL: two\tcells  [HTTP 500: a\001b]  \nsecond line\nFAIL: overwritten\rthe last text  \ncounts 2\n' \
    "$([[ $f == */lib.sh ]] || printf '  (t+0.0s)')" >"$T/$name.want"
  if cmp -s "$T/$name.plain" "$T/$name.want"; then
    pass "$f: text output with T111_RESULTS unset is the expected bytes"
  else
    bad "$f: text output differs: $(diff "$T/$name.want" "$T/$name.plain" | head -5 | cat -v)"
  fi
  if cmp -s "$T/$name.plain" "$T/$name.set"; then
    pass "$f: the same bytes with T111_RESULTS set"
  else
    bad "$f: the text output changes with T111_RESULTS set"
  fi
  if python3 -I -B - "$OS" "$T/$name.jsonl" "$T/$name.set" "$f" <<'EOF'; then
import json, sys
from pathlib import Path
root, emit, log, harness = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4]
got = [json.loads(line) for line in emit.read_bytes().decode("utf-8").split("\n") if line]
phase = None if harness.endswith("6-transport/verify/lib.sh") else "4. a phase"
want = [("ok", "plain description"), ("ok", 'quotes " and \\ backslash $(x) `y` %s ü'),
        ("FAIL", "two\tcells  [HTTP 500: a\x01b]"), ("FAIL", "the last text")]
assert [(o["status"], o["text"]) for o in got] == want, got
assert all(o.get("phase") == phase for o in got), got
sys.path.insert(0, root + "/verify")
from t111 import adapters
from t111.schema import Check
check = Check(id="fx", kind="ns", cmd=["bash", "x.sh"], cwd=".", tier="fast", layers=[1], adapter="okfail",
              strength="C", timeout_s=1)
scope = adapters.base_scope(check, adapters.AdapterContext(root=Path(root), scratch=emit.parent, tmp=emit.parent,
                                                           results=emit, timed_out=False, seam_map=None))
parser = adapters.OkFail(scope)
for no, text in adapters.read_lines(log):
    parser.feed(no, text)
merged = adapters.merge_emitted(adapters.read_emitter(emit, scope, parser.lines_of), list(parser.recs), check, scope)
assert [r.status for r in merged] == ["PASS", "PASS", "FAIL", "FAIL"], [(r.status, r.id, r.reason) for r in merged]
EOF
    pass "$f: one JSON line per result, read back by the runner as one record each"
  else
    bad "$f: the emitted lines are wrong or the runner does not match them to the log"
  fi
  if (cd "$T" && T111_RESULTS=$T/no/such/dir/file bash "$T/$name") >"$T/$name.nowrite" 2>&1 && cmp -s "$T/$name.plain" "$T/$name.nowrite"; then
    pass "$f: an unwritable results file changes nothing under set -e"
  else
    bad "$f: an unwritable results file changes the run"
  fi
done

# unset writes nothing at all; SKIPPED carries its reason
# shellcheck source=verify/lib/result.sh
. "$OS/verify/lib/result.sh"
(cd "$T" && mkdir empty && cd empty && t111_result FAIL x && [ -z "$(ls -A)" ]) &&
  pass "t111_result with T111_RESULTS unset creates no file" || bad "t111_result with T111_RESULTS unset left a file"
T111_RESULTS=$T/skip.jsonl t111_result SKIPPED "an item" 'no "tool"'
if [ "$(cat "$T/skip.jsonl" 2>/dev/null)" = '{"status":"SKIPPED","text":"an item","reason":"no \"tool\""}' ]; then
  pass "SKIPPED carries its reason"
else
  bad "SKIPPED line: $(cat "$T/skip.jsonl" 2>/dev/null)"
fi

if [ "$FAILS_GATE" -eq 0 ]; then
  echo "result-gate: ALL CASES GREEN"
  exit 0
fi
echo "result-gate: $FAILS_GATE case(s) failed"
exit 1
