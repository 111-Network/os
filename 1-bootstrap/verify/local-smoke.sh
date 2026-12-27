#!/bin/sh
# verify/local-smoke.sh — the locally-runnable verification subset (T16).
# Every LOCALLY gate from verify/README.md, in one shot. Exits 0 on all-pass;
# skips are printed (SKIPPED), never silently. A gate that exits 77 is SKIPPED.
# Each gate's log is its own file under a mktemp -d, kept when a gate failed.
set -u

cd "$(dirname "$0")/.." || exit 1
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
for tc in "$HOME"/.local/toolchains/*/bin; do
  [ -d "$tc" ] && PATH="$tc:$PATH"
done
export PATH

FAILS=0
SKIPS=0
N=0
say() { printf '%s\n' "smoke: $*"; }
LOGDIR=$(mktemp -d "${TMPDIR:-/tmp}/111-local-smoke.XXXXXX") || exit 1
trap 'if [ "$FAILS" -eq 0 ]; then rm -rf "$LOGDIR"; fi' EXIT
gate() { # $1 = name; shift = command
  _name=$1
  shift
  N=$((N + 1))
  _log=$LOGDIR/gate-$N.log
  "$@" >"$_log" 2>&1
  case $? in
    0) say "PASS  $_name" ;;
    77)
      say "SKIPPED $_name ($(tail -n 1 "$_log"))"
      SKIPS=$((SKIPS + 1))
      ;;
    *)
      say "FAIL  $_name (see $_log)"
      FAILS=$((FAILS + 1))
      ;;
  esac
}
skip() { # a gate not run at all
  say "SKIPPED $*"
  SKIPS=$((SKIPS + 1))
}

say "== Layer 1 local verification =="

gate "F1 mid-extract kill heals" cargo test --test install_flow f1_torn_stage_heals -- --quiet
gate "F2 crash-before-READY reverts" cargo test --test helper_guard f2_crash -- --quiet
gate "F3 READY-but-503 reverts" cargo test --test helper_guard f3_ready -- --quiet
gate "F4 corrupt identity quarantines" cargo test --lib identity::tests::corrupt -- --quiet
gate "F5 clock skew refused/surfaced" sh -c 'cargo test --test install_flow clock_skew -- --quiet && cargo test --test updater_stage clock_skew -- --quiet'
gate "F6 stale/replay manifest refused" cargo test --test updater_stage -- --quiet
gate "V5 injection bounds (e2e chunker unit)" cargo test --test phone_flow -- --quiet
gate "V7 shim 32-bit + full shim harness" sh shim/tests/run.sh
gate "cross-build refuses a missing/stale UI" sh scripts/tests/cross-build-ui-gate.sh
gate "V12 interrupted-unpack resume (idempotent install)" cargo test --test install_flow happy_path -- --quiet
# V13: p_align from the existing dist binary, else rebuild first (nested quoting via file)
if [ "$(readelf -lW /tmp/dist-test/111-aarch64-unknown-linux-musl 2>/dev/null | awk '$1=="LOAD"{print $NF; exit}')" != "0x4000" ]; then
  scripts/cross-build.sh --allow-no-ui 2026.10.12 /tmp/dist-test >/dev/null 2>&1
fi
gate "V13 16KB p_align (cross-build assert)" sh -c 'readelf -lW /tmp/dist-test/111-aarch64-unknown-linux-musl | grep -q "0x4000"'
gate "Termux assets dry-run" sh termux/tests/dryrun.sh
gate "full cargo suite (all modules)" cargo test --quiet

say "== Layer 5 local verification (os/5-messaging/README.md §19 L1, §20) =="
# mesh111 workspace: fmt, clippy, tests (two nodes + hub in-process, loss injection), musl check ×2
# with SQLCipher + vendored OpenSSL compiled for both targets.
gate "L5 messaging check (mesh111: fmt/clippy/test/musl ×2)" sh ../5-messaging/scripts/check.sh
gate "L5 manifest entries (meshmud / web bundle / presence lock)" cargo test --test manifest_layer5 -- --quiet
gate "L5 build-script gates (meshmud / meshtastic-web pins)" sh scripts/notices/tests/build-scripts-gate.sh
if command -v python3 >/dev/null 2>&1; then
  gate "L5 presence sidecar (no send path, hardened output)" sh ../5-messaging/sidecars/meshtastic-presence/run-tests.sh
else
  skip "L5 presence sidecar (python3 not found)"
fi

# namespace e2e attempt (V8-variant) — SKIP when unshare is unavailable
if command -v unshare >/dev/null 2>&1 && unshare -rm true 2>/dev/null; then
  gate "V8-variant namespace install" sh verify/linux-e2e.sh --namespace
else
  skip "V8-variant namespace install (unshare unavailable) — VM runbook in verify/linux-e2e.sh"
fi

# Layer 4 end-to-end, last gate: UI build, `111 daemon` + `111-agent` + stub model
# in a user/net/pid namespace, /api/v1 + LAN pairing + relay + events assertions.
if ! command -v pnpm >/dev/null 2>&1; then
  skip "L4 interface smoke (pnpm not found — the UI cannot be built) — run ../4-interface/verify/smoke.sh where pnpm exists"
elif ! unshare -rn true 2>/dev/null; then
  skip "L4 interface smoke (unprivileged unshare unavailable) — run ../4-interface/verify/smoke.sh where it is"
else
  gate "L4 interface smoke (../4-interface/verify/smoke.sh)" bash ../4-interface/verify/smoke.sh
fi

echo
if [ "$FAILS" -eq 0 ]; then
  if [ "$SKIPS" -eq 0 ]; then
    say "ALL LOCAL GATES GREEN"
  else
    say "LOCAL GATES GREEN ($SKIPS SKIPPED — not a full run)"
  fi
  exit 0
else
  say "$FAILS gate(s) failed"
  exit 1
fi
