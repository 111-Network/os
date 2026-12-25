#!/bin/sh
# Aggregate verification for os/1-bootstrap. Run from the layer root.
#
# Stages: fmt · clippy · musl check ×2 · test · shellcheck · notices (+ the Layer 5 build-script gates)
# · systemd-analyze · messaging (the mesh111 workspace: fmt/clippy/test/musl ×2) · G2, the SQLCipher
# static link (os/5-messaging/README.md §19 L1, §20 G2: mesh111's test binaries linked for both musl
# targets and asserted static, the mesh111 lib tests asserted to carry SQLCipher + the vendored
# OpenSSL, the x86_64 ones run) · presence sidecar · ui. Any failure stops the run; CHECK_KEEP_GOING=1
# runs every stage instead, prints `FAIL: stage <name>` under each failed one and ends RED, exit 1. (Ignored under
# verify/run.py, whose stage parser reads a run that went on as if the failed stage had passed.)
#
# The last line says what ran: "ALL GREEN" only when every stage ran and passed. A stage whose tool
# is absent or cannot run here says SKIPPED and the run ends "GREEN (… SKIPPED — not a lock run)". G2
# needs both musl cross toolchains; REQUIRE_G2=1 (lock runs, the release checklist) fails instead of
# skipping it.
#
# CARGO_TARGET_DIR is honoured (parallel builders keep private target dirs).
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
# musl cross toolchains, pinned CC/AR/linkers, the SQLite/OpenSSL escape hatches unset, and the
# static_elf / sqlcipher_linked / openssl_src_version assertions: scripts/musl-env.sh, the env
# scripts/cross-build.sh builds releases with (../5-messaging/scripts/check.sh exports the same CC/AR).
# shellcheck source=scripts/musl-env.sh
. scripts/musl-env.sh

SKIPPED=""
skipped() { # STAGE — record a stage that did not run (the last line names it)
  SKIPPED="$SKIPPED${SKIPPED:+, }$1"
}
MUSL=0
if musl_toolchains_present; then
  MUSL=1
elif [ "${REQUIRE_G2:-0}" = 1 ]; then
  echo "FAIL: REQUIRE_G2=1 but the musl cross toolchains are absent (~/.local/toolchains: x86_64- and aarch64-linux-musl-gcc/-ar), so G2 cannot run" >&2
  exit 1
fi

KEEP=${CHECK_KEEP_GOING:-0}
if [ "$KEEP" = 1 ] && [ -n "${T111_CHECK:-}" ]; then
  echo "note: CHECK_KEEP_GOING is ignored under verify/run.py"
  KEEP=0
fi
FAILED=""
# run STAGE CMD… — one command of a stage. Without keep-going `set -e` stops the gate on its failure as ever; with
# it the command runs in a subshell (`set -e` holds inside: no `||` around it) and a failure is recorded.
run() {
  run_stage=$1
  shift
  if [ "$KEEP" != 1 ]; then
    "$@"
    return 0
  fi
  set +e
  (
    set -e
    "$@"
  )
  run_rc=$?
  set -e
  if [ "$run_rc" != 0 ]; then
    echo "FAIL: stage $run_stage (exit $run_rc)"
    case ", $FAILED, " in
      *", $run_stage, "*) ;;
      *) FAILED="$FAILED${FAILED:+, }$run_stage" ;;
    esac
  fi
}

echo "== fmt =="
run fmt cargo fmt --all -- --check
echo "== clippy (host) =="
run clippy cargo clippy --all-targets -- -D warnings
if [ "$MUSL" = 1 ]; then
  echo "== check (musl x86_64) =="
  run "musl check x86_64" cargo check --target x86_64-unknown-linux-musl
  echo "== check (musl aarch64) =="
  run "musl check aarch64" cargo check --target aarch64-unknown-linux-musl
else
  echo "!! musl cross toolchains absent (~/.local/toolchains: x86_64- and aarch64-linux-musl-gcc/-ar) — musl checks SKIPPED"
  skipped "musl checks"
fi
echo "== test (host) =="
# Eight tests assume a non-root user (6-transport/TASKS.md:80; verify/checks.toml [[known]] euid0): the phone
# preflight refuses root (adb.rs) and a 0o500 directory does not stop root. As root they are skipped by name and
# listed; a non-root run (CI, the owner's machine) runs them all.
if [ "$(id -u)" = 0 ]; then
  root_only="preflight_happy preflight_two_devices_refused preflight_serial_flag_selects preflight_sdk21_refused
    preflight_armeabi_refused preflight_bbk_old_build_refused_and_override preflight_miui_simless_refused_with_sim_ok
    message_proposals_are_checked_then_applied_once"
  skips=""
  names=""
  for t in $root_only; do skips="$skips --skip $t"; names="$names $t"; done
  echo "note: running as root: skipping the eight non-root tests:$names"
  # shellcheck disable=SC2086 # one --skip per word
  run test cargo test -- $skips
else
  run test cargo test
fi
echo "== shellcheck =="
shellcheck_layer1() {
  find shim termux verify scripts -type f \( -name '*.sh' -o -name 'install.sh' \) -print0 2>/dev/null | xargs -0 -r shellcheck -s sh
}
if command -v shellcheck >/dev/null 2>&1; then
  run shellcheck shellcheck_layer1
  # the Layer 5 scripts this gate runs
  run shellcheck shellcheck -s sh ../5-messaging/scripts/check.sh ../5-messaging/sidecars/meshtastic-presence/run-tests.sh
else
  echo "shellcheck not found — SKIPPED"
  skipped shellcheck
fi
echo "== gate assertions (hermetic: musl-env.sh self-test, this script's summary + G2 asserts, cross-build UI gate + release asserts) =="
# scripts/musl-env.sh: escape hatches unset, CC/AR pins (same as messaging), SQLCipher/OpenSSL/static asserts.
run "gate assertions" sh scripts/musl-env-test.sh
# This script's last line and G2 asserts, and messaging's musl gate, on a synthetic tree (B1 m2, m3).
run "gate assertions" sh scripts/tests/check-summary-gate.sh
# cross-build.sh: the UI gate and the toolchain refusal before any build; the release asserts (B1 m1).
run "gate assertions" sh scripts/tests/cross-build-ui-gate.sh
run "gate assertions" sh scripts/tests/cross-build-asserts-gate.sh
echo "== notices =="
# THIRD-PARTY-NOTICES.md records the lockfile hashes it was generated from; fail when one moved.
# Offline hash compare only. Fix: python3 -I scripts/gen-notices.py (needs cargo + pnpm, no network).
if command -v python3 >/dev/null 2>&1; then
  run notices python3 -I scripts/gen-notices.py --check
  echo "== notices generator tests (Go / Python-venv / pin paths; SQLCipher + OpenSSL notices) =="
  run "notices generator tests" python3 -I -B -m unittest discover -s scripts/notices/tests
  run "notices generator tests" python3 -I -B -m unittest discover -s scripts/tests -p 'test_*.py'
else
  echo "python3 not found — notices check SKIPPED"
  skipped notices
fi
echo "== build scripts (meshmud-build.sh / meshtastic-web-build.sh verify paths, hermetic) =="
# Pins, tarball/asset sha256, tag commit, go.mod/go.sum snapshots vs the notices data, the
# release-asset completeness rule, the "Go is CI-only" stop — against synthetic tarballs; no network.
if command -v git >/dev/null 2>&1; then
  run "build scripts" sh scripts/notices/tests/build-scripts-gate.sh
else
  echo "git not found — build-scripts gate SKIPPED"
  skipped "build-scripts gate"
fi
echo "== systemd-analyze =="
# Layer 9 L2 (§3.3 rule 2): the unit carries the witness as an unprivileged ExecStopPost (no `+`), keeps
# Restart=always and StartLimitIntervalSec=0, and has no OnFailure=.
witness_unit() {
  if [ -f systemd/111node.service ]; then
    grep -qx 'ExecStopPost=/usr/local/bin/111 heal-witness' systemd/111node.service ||
      { echo "FAIL: systemd/111node.service lacks 'ExecStopPost=/usr/local/bin/111 heal-witness' (no + prefix)" >&2; exit 1; }
    if ! grep -qx 'Restart=always' systemd/111node.service || ! grep -qx 'StartLimitIntervalSec=0' systemd/111node.service; then
      echo "FAIL: systemd/111node.service must keep Restart=always and StartLimitIntervalSec=0" >&2; exit 1
    fi
    if grep -q '^OnFailure=' systemd/111node.service; then
      echo "FAIL: systemd/111node.service must not set OnFailure=" >&2; exit 1
    fi
    echo "witness: ExecStopPost=heal-witness present, Restart=always, StartLimitIntervalSec=0, no OnFailure="
  fi
}
run systemd-analyze witness_unit
# verify resolves units by name — point it at a temp unit dir (systemd 249 lacks `verify --root` and absolute-path
# FILE handling is version-dependent), then at the host's own (the trailing colon), which has sysinit.target and the
# rest. /bin/sh stands in for the 111 binary, which no build box has installed. A misspelled key is only a message
# (exit 0), so a line that names one of our units fails the stage as a bad exit does; a line about a host unit does not.
systemd_verify() {
  SC_T=$(mktemp -d)
  SC_RC=0
  for SC_U in systemd/*.service systemd/*.path; do
    sed 's#/usr/local/bin/111#/bin/sh#' "$SC_U" >"$SC_T/${SC_U##*/}" || SC_RC=1
  done
  SC_OUT=$(SYSTEMD_UNIT_PATH="$SC_T:" systemd-analyze verify 111node.service 111node-update.path 111node-update.service 2>&1) || SC_RC=$?
  rm -rf "$SC_T"
  if [ "$SC_RC" != 0 ] || printf '%s\n' "$SC_OUT" | grep -qE '(^|[/ ])111node(-update)?\.(service|path)'; then
    printf '%s\n' "$SC_OUT" >&2
    echo "FAIL: systemd-analyze verify refuses a unit of systemd/ (exit $SC_RC)" >&2
    return 1
  fi
}
if ! command -v systemd-analyze >/dev/null 2>&1 || ! ls systemd/*.service >/dev/null 2>&1; then
  echo "systemd-analyze or the units absent — SKIPPED"
  skipped systemd-analyze
elif ! systemd-analyze --man=no verify basic.target; then
  # the control: a tool that refuses the host's own basic.target (no units installed, a sandbox it cannot run in)
  # would refuse ours whatever they say
  echo "systemd-analyze cannot verify a host unit here — SKIPPED"
  skipped systemd-analyze
else
  run systemd-analyze systemd_verify
fi
echo "== messaging (mesh111 workspace) =="
# fmt, clippy -D warnings, tests, musl check ×2 (SQLCipher + vendored OpenSSL compiled for both targets).
run messaging sh ../5-messaging/scripts/check.sh

# g2_link TRIPLE MACHINE — link (not run) mesh111's test binaries for TRIPLE; every one must be a
# static MACHINE ELF, and the mesh111 lib-test binary (the store tests) must carry SQLCipher's codec
# and the vendored OpenSSL. Sets G2_BINS (binaries) and G2_CIPHER (binaries carrying both).
g2_link() {
  g2_json=$(mktemp)
  (cd ../5-messaging && cargo test --workspace --no-run --target "$1" --message-format=json >"$g2_json")
  g2_list=$(mktemp)
  python3 -I -c 'import json, sys
for line in sys.stdin:
    try:
        m = json.loads(line)
    except ValueError:
        continue
    if m.get("reason") == "compiler-artifact" and m.get("executable"):
        kinds = m["target"]["kind"]
        kind = "lib" if "lib" in kinds else kinds[0]
        print(kind, m["target"]["name"], m["executable"])' <"$g2_json" >"$g2_list"
  rm -f "$g2_json"
  G2_BINS=0
  G2_CIPHER=0
  g2_lib=0
  while read -r kind name bin; do
    G2_BINS=$((G2_BINS + 1))
    static_elf "$bin" "$2"
    if [ "$kind" = lib ] && [ "$name" = mesh111 ]; then
      sqlcipher_linked "$bin" "$OSSL_VER"
      g2_lib=1
    fi
    if sqlcipher_linked "$bin" "$OSSL_VER" 2>/dev/null; then
      G2_CIPHER=$((G2_CIPHER + 1))
    fi
  done <"$g2_list"
  rm -f "$g2_list"
  [ "$G2_BINS" -gt 0 ] || { echo "FAIL: no $1 test binaries were linked" >&2; exit 1; }
  [ "$g2_lib" = 1 ] || { echo "FAIL: the mesh111 lib-test binary is not among the $1 test binaries" >&2; exit 1; }
}

# The OpenSSL release openssl-src vendors (its `+<ver>` crate-version suffix), asserted in the binaries.
ossl_ver() {
  OSSL_VER=$(openssl_src_version ../5-messaging/Cargo.lock)
  [ -n "$OSSL_VER" ] || { echo "FAIL: ../5-messaging/Cargo.lock lists no openssl-src (+<OpenSSL version>)" >&2; exit 1; }
}
g2_x86_64() {
  ossl_ver
  g2_link x86_64-unknown-linux-musl X86-64
  echo "ok: $G2_BINS x86_64 test binaries static X86-64 (no INTERP/NEEDED); $G2_CIPHER carry SQLCipher (cipher_plaintext_header_size) + OpenSSL $OSSL_VER, the mesh111 lib tests among them"
  (cd ../5-messaging && cargo test --workspace --quiet --target x86_64-unknown-linux-musl)
}
g2_aarch64() {
  ossl_ver
  g2_link aarch64-unknown-linux-musl AArch64
  echo "ok: $G2_BINS aarch64 test binaries static AArch64 (no INTERP/NEEDED); $G2_CIPHER carry SQLCipher (cipher_plaintext_header_size) + OpenSSL $OSSL_VER, the mesh111 lib tests among them"
}
if [ "$MUSL" = 1 ]; then
  # §20 G2: the static link, not only the compile. x86_64-musl test binaries are static and run here —
  # every store test opens, writes and prunes a real SQLCipher database inside a static musl binary.
  # aarch64 links only (no emulator on this box: running it is the recorded external gate).
  echo "== G2: SQLCipher static link + run (mesh111 tests, musl x86_64) =="
  run "G2 x86_64" g2_x86_64
  echo "== G2: SQLCipher static link (mesh111 tests, musl aarch64; run = external gate G2) =="
  run "G2 aarch64" g2_aarch64
else
  echo "!! musl cross toolchains absent — G2 (SQLCipher static link) SKIPPED; REQUIRE_G2=1 makes this a failure"
fi
echo "== presence sidecar (meshtastic-presence: tests + venv lock structure) =="
if command -v python3 >/dev/null 2>&1; then
  run "presence sidecar" sh ../5-messaging/sidecars/meshtastic-presence/run-tests.sh
  run "presence sidecar" python3 -I ../5-messaging/sidecars/meshtastic-presence/gen_lock.py --verify
else
  echo "python3 not found — sidecar checks SKIPPED"
  skipped "presence sidecar"
fi
echo "== ui =="
# Layer 4 dashboard (embedded into `111`): typecheck, vitest, vite build, size budget (D21 gate as is).
if command -v pnpm >/dev/null 2>&1; then
  if [ ! -f ../4-interface/ui/node_modules/.modules.yaml ]; then
    run ui pnpm --dir ../4-interface/ui install --frozen-lockfile
  fi
  run ui pnpm --dir ../4-interface/ui check
else
  echo "pnpm not found — UI checks SKIPPED (4-interface/ui: pnpm check = typecheck + test + build + budget)"
  skipped ui
fi
if [ -n "$FAILED" ]; then
  echo "RED (FAILED: $FAILED)"
  exit 1
fi
if [ "$MUSL" != 1 ]; then
  echo "GREEN (G2 SKIPPED — not a lock run)${SKIPPED:+; also skipped: $SKIPPED}"
elif [ -n "$SKIPPED" ]; then
  echo "GREEN ($SKIPPED SKIPPED — not a lock run)"
else
  echo "ALL GREEN"
fi
