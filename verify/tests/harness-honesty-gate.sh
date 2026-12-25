#!/usr/bin/env bash
# verify/tests/harness-honesty-gate.sh — a harness must not end green (or SKIPPED) on a broken run (test system
# options.md §1 fact 5, row X5 a–e; (f) is its own test, 4-interface/ui/test/gen.test.ts). Hermetic: the real
# scripts, copied into a scratch tree whose unshare, ip, cargo, node, ss and every called gate are stubs.
#   a  smoke.sh (both modes) and panel-lint.sh: a command failing in the namespace run prints `FAIL: aborted in
#      <phase> at line N`; an unbound variable (no ERR trap) is caught by the missing DONE=1; an inner run cut down to
#      its preamble and end marker reads GREEN.
#   b  lib.sh skip_or_fail after a FAIL ends `<G>: 1 FAIL`; without one it is SKIPPED.
#   c  bridge.sh stops at a failed cargo build, a stale binary present.
#   d  local-smoke.sh: exit 77 is SKIPPED and the last line counts it; a failed gate keeps its own log.
#   e  carrier.sh --smoke writes under T111_SCRATCH; without ss or pgrep it is SKIPPED.
# the stub bodies and the injected lines are literal text
# shellcheck disable=SC2016
set -u

HERE=$(cd "$(dirname "$0")" && pwd)
OS=$(cd "$HERE/../.." && pwd)
T=$(mktemp -d "${TMPDIR:-/tmp}/111-honesty-gate.XXXXXX") || exit 1
trap 'rm -rf "${T:?}"' EXIT
FAILS_GATE=0
pass() { printf 'honesty-gate: ok: %s\n' "$*"; }
bad() {
  printf 'honesty-gate: FAIL: %s\n' "$*" >&2
  printf '%s\n' "$OUT" | tail -n 15 | sed 's/^/  out| /' >&2
  FAILS_GATE=$((FAILS_GATE + 1))
}
# shellcheck source=1-bootstrap/scripts/tests/fakes.sh
. "$OS/1-bootstrap/scripts/tests/fakes.sh"

R=$T/os
OUT=""
# put FILE... — the real file, at the same path in the scratch tree
put() {
  local f
  for f in "$@"; do
    mkdir -p "$R/$(dirname "$f")"
    cp "$OS/$f" "$R/$f"
  done
}
# say PATH [BODY] — a stub script in the scratch tree
say() {
  mkdir -p "$R/$(dirname "$1")"
  printf '%s\n' "${2:-exit 0}" >"$R/$1"
}
put verify/lib/result.sh 4-interface/verify/smoke.sh 4-interface/verify/panel-lint.sh 6-transport/verify/lib.sh \
  6-transport/verify/root.sh 6-transport/verify/bridge.sh 7-relay/verify/lib.sh 7-relay/verify/carrier.sh \
  7-relay/verify/stub-ntfy.py 1-bootstrap/verify/local-smoke.sh 1-bootstrap/docs/release-checklist.md \
  1-bootstrap/manifest/gen-manifest.py
mkdir -p "$T/tmp" "$T/home" "$T/tgt/debug" "$R/3-intelligence" "$R/5-messaging"

# ---- the stubs
S=$T/stubs
for t in curl jq nsenter ss; do stub "$t" "$S"; done
stub pgrep "$S" 'exit 1'
stub node "$S"
stub unshare "$S" 'while [ $# -gt 0 ]; do case $1 in -*) shift ;; *) break ;; esac; done
exec "$@"'
stub ip "$S" '[ "$*" != "link set lo up" ] || exit "${FAKE_IP_RC:-0}"
exit 0'
stub cargo "$S" 'echo "cargo $*" >>"$FAKE/cargo.log"
exit 101'
NID=$(printf 'a%.0s' $(seq 1 64))
stub 111 "$T/tgt/debug" "echo $NID"
stub 111-agent "$T/tgt/debug"

# run SCRIPT [VAR=VALUE...] [-- ARG...] — in the scratch tree, a clean environment; output in $OUT, status in $RC
# the time limit: a harness that goes on past a broken step may wait on a stub for ever
run() {
  local script=$R/$1
  shift
  local envs=()
  while [ $# -gt 0 ] && [ "$1" != -- ]; do
    envs+=("$1")
    shift
  done
  [ $# -eq 0 ] || shift
  OUT=$(env -i HOME="$T/home" PATH="$S:/usr/local/bin:/usr/bin:/bin" TMPDIR="$T/tmp" FAKE="$T" \
    CARGO_TARGET_DIR="$T/tgt" SMOKE_SKIP_BUILD=1 PANEL_LINT_SKIP_BUILD=1 "${envs[@]}" timeout -k 5 60 bash "$script" "$@" 2>&1)
  RC=$?
}
has() { printf '%s\n' "$OUT" | grep -qE -- "$1"; }
last() { printf '%s\n' "$OUT" | tail -n 1; }

# ---- a: the abort line and the DONE marker
say 4-interface/verify/stub-meshmud.py ''
say 4-interface/verify/cdp/placeholder-bundle/index.html 'stub'
say 4-interface/ui/dist/index.html 'stub'
say 4-interface/ui/dist/assets/app.js 'stub'
say 0-knowledge/entry.md 'stub'

# harness FILE TAG FIRST-PHASE ARG... — the three cases for one inner run
harness() {
  local f=$1 tag=$2 first=$3 name
  shift 3
  name="$f${1:+ $1}"
  put "$f"
  run "$f" FAKE_IP_RC=1 -- "$@"
  if [ "$RC" = 1 ] && printf '%s\n' "$OUT" | grep -F "FAIL: aborted in $first at line " | grep -qE ' at line [0-9]+$' && has "^$tag RED" && ! has "^$tag GREEN"; then
    pass "$name: a failing command in the namespace run → FAIL: aborted in $first, rc 1"
  else
    bad "$name: forced abort (rc=$RC)"
  fi
  awk -v p="  phase \"$first\"" '{ print } index($0, p) == 1 { print "  : \"$GATE_UNBOUND\"" }' "$OS/$f" >"$R/$f"
  run "$f" -- "$@"
  if [ "$RC" = 1 ] && has 'GATE_UNBOUND: unbound variable' && has '^FAIL: the namespace run did not finish' && ! has "^$tag GREEN"; then
    pass "$name: an unbound variable (no ERR trap) → red through the missing DONE=1"
  else
    bad "$name: unbound variable (rc=$RC)"
  fi
}
# clean FILE TAG PHASE ARG... — the inner run cut to preamble, first phase and end marker
clean() {
  local f=$1 tag=$2 first=$3
  shift 3
  put "$f"
  awk -v p="  phase \"$first\"" 'index($0, p) == 1 { print; cut = 1; next } $0 == "  INNER_DONE=1" { cut = 0 } !cut' \
    "$OS/$f" >"$R/$f"
  run "$f" -- "$@"
  if [ "$RC" = 0 ] && has "^$tag GREEN"; then
    pass "$f${1:+ $1}: a finished inner run says DONE=1 and reads GREEN"
  else
    bad "$f${1:+ $1}: clean run (rc=$RC)"
  fi
}
SM=4-interface/verify/smoke.sh
PL=4-interface/verify/panel-lint.sh
harness "$SM" SMOKE "4. namespace + daemon"
harness "$SM" SMOKE "4. namespaces: br0 10.111.0.1/24 + one netns per node (veth)" --three-node
harness "$PL" PANEL-LINT "3. namespace + node"
clean "$SM" SMOKE "4. namespace + daemon"
clean "$SM" SMOKE "4. namespaces: br0 10.111.0.1/24 + one netns per node (veth)" --three-node
clean "$PL" PANEL-LINT "3. namespace + node"

# ---- b: skip_or_fail
say b.sh "set -u
LOGS=$T/tmp/l W=$T/tmp/w
. $R/6-transport/verify/lib.sh
[ \"\${1:-}\" != fail ] || fail 'a check'
skip_or_fail G9 'a tool is absent'"
run b.sh -- fail
if [ "$RC" = 1 ] && [ "$(last)" = "G9: 1 FAIL" ] && ! has SKIPPED; then
  pass "lib.sh: skip_or_fail after a FAIL ends red, never SKIPPED"
else
  bad "skip_or_fail after a FAIL (rc=$RC)"
fi
run b.sh
if [ "$RC" = 0 ] && [ "$(last)" = "G9 SKIPPED: a tool is absent" ]; then
  pass "lib.sh: skip_or_fail with nothing failed is SKIPPED, rc 0"
else
  bad "skip_or_fail alone (rc=$RC)"
fi

# ---- c: bridge.sh, a failed build beside the stale 111 in $T/tgt
: >"$T/cargo.log"
run 6-transport/verify/bridge.sh SMOKE_SKIP_BUILD=0
# the last line is bridge.sh's own "scratch kept" note, after the verdict
if [ "$RC" = 1 ] && has '^FAIL: cargo build --bin 111' && has '^G1: 1 FAIL$' &&
  [ "$(wc -l <"$T/cargo.log")" = 1 ] && ! has SKIPPED; then
  pass "bridge.sh: a failed cargo build is a FAIL and the run stops there"
else
  bad "bridge.sh failed build (rc=$RC)"
fi

# ---- d: local-smoke.sh
L=1-bootstrap
for f in "$L/shim/tests/run.sh" "$L/scripts/tests/cross-build-ui-gate.sh" "$L/termux/tests/dryrun.sh" \
  "$L/scripts/notices/tests/build-scripts-gate.sh" "$L/verify/linux-e2e.sh" 5-messaging/scripts/check.sh \
  5-messaging/sidecars/meshtastic-presence/run-tests.sh 4-interface/verify/smoke.sh; do
  say "$f"
done
D=$T/dstubs
stub readelf "$D" 'echo "LOAD 0x0 0x4000"'
stub cargo "$D" 'case "$*" in
  *phone_flow*) echo "no phone here"; exit 77 ;;
  *f2_crash*) echo MARK-F2; [ -z "${FAKE_RED:-}" ] || exit 1 ;;
  *f3_ready*) echo MARK-F3 ;;
esac
exit 0'
run "$L/verify/local-smoke.sh" PATH="$D:$S:/usr/local/bin:/usr/bin:/bin"
n=$(printf '%s\n' "$OUT" | grep -c '^smoke: SKIPPED ')
if [ "$RC" = 0 ] && has '^smoke: SKIPPED V5 .*\(no phone here\)' &&
  [ "$(last)" = "smoke: LOCAL GATES GREEN ($n SKIPPED — not a full run)" ]; then
  pass "local-smoke.sh: exit 77 is SKIPPED and the last line says it was not a full run"
else
  bad "local-smoke.sh exit 77 (rc=$RC)"
fi
run "$L/verify/local-smoke.sh" PATH="$D:$S:/usr/local/bin:/usr/bin:/bin" FAKE_RED=1
log=$(printf '%s\n' "$OUT" | sed -n 's/^smoke: FAIL  F2 .*(see \(.*\))$/\1/p')
if [ "$RC" = 1 ] && [ -n "$log" ] && [ "$(cat "$log" 2>/dev/null)" = MARK-F2 ]; then
  pass "local-smoke.sh: a failed gate keeps a log of its own under mktemp -d"
else
  bad "local-smoke.sh per-gate log (rc=$RC, log: $log)"
fi

# ---- e: carrier.sh --smoke
C=$T/cstubs
stub cargo "$C" '{
  for s in "## Requests" "## The 4,096 / 4,097 B boundary" "## 429" "## \`since\` after a stub restart" \
    "## Keepalive and the 5B thread" "## RSS during a flush" "## Bytes per frame" "## Owner-server items"; do
    echo "$s"
  done
  for _ in 1 2 3 4 5 6 7 8 9 10 11; do echo "not run from this box"; done
} >"$NTFY_SMOKE_LOG"'
run 7-relay/verify/carrier.sh PATH="$C:$S:/usr/local/bin:/usr/bin:/bin" T111_SCRATCH="$T/scratch" -- --smoke
if [ "$RC" = 0 ] && compgen -G "$T/scratch/logs/ntfy-smoke-*-stub.md" >/dev/null && [ ! -e "$R/7-relay/verify/logs" ]; then
  pass "carrier.sh --smoke: under T111_SCRATCH the log goes there, the tracked tree is not written"
else
  bad "carrier.sh --smoke log place (rc=$RC)"
fi
for gone in ss pgrep; do
  P=$T/no-$gone
  tools=(bash dirname basename mkdir mktemp rm python3 timeout)
  sysbin "$P" "${tools[@]}" || exit 1
  stub cargo "$P"
  [ "$gone" = ss ] || stub ss "$P"
  [ "$gone" = pgrep ] || stub pgrep "$P" 'exit 1'
  run 7-relay/verify/carrier.sh PATH="$P" -- --smoke
  if [ "$RC" = 0 ] && [ "$(last)" = "G10 SKIPPED: $gone is absent" ]; then
    pass "carrier.sh --smoke: without $gone it is SKIPPED, not a pass on a missing answer"
  else
    bad "carrier.sh without $gone (rc=$RC)"
  fi
done

if [ "$FAILS_GATE" -eq 0 ]; then
  echo "honesty-gate: ALL CASES GREEN"
  exit 0
fi
echo "honesty-gate: $FAILS_GATE case(s) failed"
exit 1
