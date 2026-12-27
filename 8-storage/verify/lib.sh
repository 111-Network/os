#!/usr/bin/env bash
# 8-storage/verify/lib.sh — shared names for the Layer 8 gate scripts (spec §18 "Gate homes").
#
# Sourced; run only as `lib.sh --selftest` (its teardown, inside `unshare -Urnm`). It sources 6-transport/verify/lib.sh (ok/note/fail/skip_or_fail/have_netns/finish and the
# REQUIRE_<GATE> + SKIPPED convention) and 6-transport/verify/root.sh (the scratch NODE111_ROOT helpers), then names
# the netns, veth, address and port names the §18 gates use, so G13–G18 never invent their own, the seam-led result
# lines and the teardown. Sourcing this file creates no namespace, link, mount, process or file and sets no trap.
# Every harness calls l8_trap, starts what it starts through l8_start, l8_netns and l8_tmpfs (so the trap ends it),
# ends with l8_finish and runs alone, never beside a 6-transport/verify/ or 7-relay/verify/ harness (AGENTS.md, Linux hygiene;
# 8-storage/TASKS.md box rules).
#
# Addresses: one private /24 per gate, 10.111.83.0/24 (G13) to 10.111.88.0/24 (G18) (RFC 1918; clear of Layer 7's
# 10.111.7x, 10.111.80 and 10.111.89 blocks). The values are T0 defaults; the row that fills a gate (V3–V8) may change
# its own block.
# shellcheck disable=SC2034
L8_VERIFY=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
L8_OS=$(cd "$L8_VERIFY/../.." && pwd)
# shellcheck source=6-transport/verify/lib.sh
. "$L8_OS/6-transport/verify/lib.sh"
# shellcheck source=6-transport/verify/root.sh
. "$L8_OS/6-transport/verify/root.sh"

L8_LOGS=$L8_VERIFY/logs # harness logs (the 7-relay/verify/logs/ precedent)

# ---- the stubs (§18 "Gate homes"); each has --selftest and describes its arguments in its header
L8_STUB_MIRROR=$L8_VERIFY/stub-mirror.py
L8_STUB_CHILD=$L8_VERIFY/stub-child.py # a debug 111 daemon runs it through NODE111_STUB_CHILD (G16 part A)
L8_GEN_PMTILES=$L8_VERIFY/gen-pmtiles.py

# ---- result lines: each ok: and FAIL: line is led by its seam id (§18 "Seam ids"); the gate ends with
# `l8_finish <GATE>` and leaves early with `skip_or_fail <GATE> <reason>` (6-transport/verify/lib.sh)
l8_ok() { local seam=$1; shift; ok "[$seam] $*"; }
l8_fail() { local seam=$1; shift; fail "[$seam] $*"; }
l8_note() { local seam=$1; shift; note "[$seam] $*"; }

# ---- teardown: what was started through these, ended by the trap however the harness exits. A pid is only a number
# that the system hands out again, so each process is remembered with its start time and each netns by its own id.
L8_PIDS=()          # processes (l8_start, l8_netns' holders, or l8_track for one started by hand)
declare -A L8_BORN=() # pid -> its start time when tracked
L8_MOUNTS=()        # tmpfs mount points, in mount order
declare -A L8_NS=() # netns name -> the pid holding it
declare -A L8_NSID=() L8_NSFD=() # netns name -> its id, and the fd that keeps that id from being reused

l8_trap() {
  trap l8_exit EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM
}
# PID's start time (field 22 of its stat line), empty once it has exited
l8_born() {
  local line fields
  line=$(cat "/proc/$1/stat" 2>/dev/null)
  read -ra fields <<<"${line##*) }"
  case ${fields[0]:-Z} in Z) ;; *) printf '%s\n' "${fields[19]}" ;; esac
}
l8_alive() { [ -n "${2:-}" ] && [ "$(l8_born "$1")" = "$2" ]; } # PID START: still that process
l8_track() {
  local pid
  for pid; do
    L8_PIDS+=("$pid")
    L8_BORN[$pid]=$(l8_born "$pid")
  done
}
# l8_start LOG CMD... -> CMD in the background, output appended to LOG, its pid in L8_PID (never call it in $(...):
# the teardown would not learn the pid)
l8_start() {
  local log=$1
  shift
  "$@" >>"$log" 2>&1 </dev/null &
  L8_PID=$!
  l8_track "$L8_PID"
}
# l8_netns NAME -> a new network namespace (inside the harness's own `unshare -Urnm`), held by a sleeping process;
# `l8_in NAME CMD...` runs CMD in it (a background one: l8_start LOG nsenter -t "${L8_NS[NAME]}" -n -- CMD...)
l8_netns() {
  local ours ns pid fd i
  [ -z "${L8_NS[$1]+held}" ] || return 1
  ours=$(readlink /proc/self/ns/net)
  unshare --net sleep 1000000 </dev/null >/dev/null 2>&1 &
  pid=$!
  for ((i = 0; i < 100; i++)); do
    ns=$(readlink "/proc/$pid/ns/net" 2>/dev/null)
    case $ns in
    "" | "$ours") sleep 0.05 ;;
    *)
      exec {fd}<"/proc/$pid/ns/net" || break
      l8_track "$pid"
      L8_NS[$1]=$pid L8_NSID[$1]=$ns L8_NSFD[$1]=$fd
      return 0
      ;;
    esac
  done
  kill "$pid" 2>/dev/null
  return 1
}
l8_in() {
  local name=$1 pid=${L8_NS[$1]:?no netns $1}
  shift
  if [ "$(readlink "/proc/$pid/ns/net" 2>/dev/null)" != "${L8_NSID[$name]}" ]; then
    printf 'l8_in: the holder of netns %s is gone\n' "$name" >&2
    return 1
  fi
  nsenter -t "$pid" -n -- "$@"
}
# l8_tmpfs DIR SIZE -> a tmpfs on DIR (G14's small root, G15 (11)'s second filesystem); needs the mount namespace
l8_tmpfs() {
  mkdir -p "$1" && mount -t tmpfs -o "size=$2,mode=0700" l8tmpfs "$1" && L8_MOUNTS+=("$1")
}
# every live pid of PID's tree, parents first
l8_tree() {
  local child children=()
  printf '%s\n' "$1"
  read -ra children -d '' < <(cat "/proc/$1/task/"*/children 2>/dev/null)
  for child in "${children[@]}"; do l8_tree "$child"; done
}
# appends PID:START of every live process of PID's tree to the caller's `found`
l8_collect() {
  local pid
  for pid in $(l8_tree "$1"); do found+=("$pid:$(l8_born "$pid")"); done
}
# TERM, up to 5 s, then KILL, for each PID:START of the caller's `found` that still names its process, each then
# reaped. Only these are waited for: a `wait` on a number left alone could sit on a later child of the harness.
l8_end() {
  local p i alive
  for p in "${found[@]}"; do l8_alive "${p%:*}" "${p#*:}" && kill -TERM "${p%:*}" 2>/dev/null; done
  for ((i = 0; i < 50; i++)); do
    alive=0
    for p in "${found[@]}"; do l8_alive "${p%:*}" "${p#*:}" && alive=1; done
    [ "$alive" = 0 ] && break
    sleep 0.1
  done
  for p in "${found[@]}"; do l8_alive "${p%:*}" "${p#*:}" && kill -KILL "${p%:*}" 2>/dev/null; done
  for p in "${found[@]}"; do [ -z "${p#*:}" ] || wait "${p%:*}" 2>/dev/null; done
}
# l8_stop PID -> a tracked process and its tree ended now, and forgotten
l8_stop() {
  local pid found=() kept=()
  [ -n "${L8_BORN[$1]+tracked}" ] || return 1
  l8_alive "$1" "${L8_BORN[$1]}" && l8_collect "$1"
  l8_end
  for pid in "${L8_PIDS[@]}"; do [ "$pid" = "$1" ] || kept+=("$pid"); done
  L8_PIDS=("${kept[@]}")
  unset 'L8_BORN[$1]'
}
# l8_umount DIR -> an l8_tmpfs mount taken down now (or found already gone), and forgotten
l8_umount() {
  local i
  if mountpoint -q "$1" && ! umount "$1" 2>/dev/null && ! umount -l "$1" 2>/dev/null; then
    l8_fail L1-L8:state-service "teardown: could not unmount $1"
    return 1
  fi
  for ((i = ${#L8_MOUNTS[@]} - 1; i >= 0; i--)); do
    [ "${L8_MOUNTS[i]}" = "$1" ] || continue
    L8_MOUNTS=("${L8_MOUNTS[@]:0:i}" "${L8_MOUNTS[@]:i+1}")
    break
  done
}
l8_teardown() {
  local pid ns fd i found=() mounts=() spaces=" ${L8_NSID[*]} "
  for pid in "${L8_PIDS[@]}"; do l8_alive "$pid" "${L8_BORN[$pid]:-}" && l8_collect "$pid"; done
  # whatever else runs inside one of our namespaces (a child that left its parent) goes with it
  if [ -n "${L8_NSID[*]}" ]; then
    for pid in /proc/[0-9]*; do
      ns=$(readlink "$pid/ns/net" 2>/dev/null)
      [ -n "$ns" ] && [[ $spaces == *" $ns "* ]] && found+=("${pid#/proc/}:$(l8_born "${pid#/proc/}")")
    done
  fi
  l8_end
  for fd in "${L8_NSFD[@]}"; do exec {fd}<&-; done
  mounts=("${L8_MOUNTS[@]}")
  for ((i = ${#mounts[@]} - 1; i >= 0; i--)); do l8_umount "${mounts[i]}"; done
  L8_PIDS=() L8_BORN=() L8_MOUNTS=() L8_NS=() L8_NSID=() L8_NSFD=()
}
# the EXIT trap: a teardown that failed makes the run red even when the harness was leaving green
l8_exit() {
  local before=$FAILS
  l8_teardown
  [ "$FAILS" = "$before" ] || exit 1
}
# l8_finish GATE -> teardown first, so a leak counts and the verdict stays the last line
l8_finish() {
  l8_teardown
  finish "$1"
}

# ---- ports (the daemon's and its children's own; the stub mirror's is ours to pick)
L8_PORT_DASH=11180     # dashboard + /api/v1 + /origin/v1 (N/dashboard/mod.rs DEFAULT_PORT; §16.7)
L8_PORT_MODEL=11181    # the stub model, spawned as llama-server by the daemon (N/intelligence.rs MODEL_PORT; G13)
L8_PORT_AGENT=11182    # the real 111-agent (N/intelligence.rs AGENT_PORT; G13)
L8_PORT_FABRIC=11183   # tcp-lan fabric listener: a member and its home hub (§6.2, §11.3; G15, G18)
L8_PORT_PANEL_LO=11190 # the panel block 11190-11229 (N/panels/mod.rs PANEL_PORTS): G16's kiwix panel listener
L8_PORT_PANEL_HI=11229
L8_PORT_CHILD=11250    # the kiwix component's declared loopback port (§9.2): kiwix-serve (G16 part B) or stub-child.py
#                        (part A), which serves on the declared port (§18 "Gate homes"; G16: 127.0.0.1:11250 only)
L8_PORT_MIRROR=11380   # stub-mirror.py (§18 "Gate homes"; G15)

# ---- G13 the node-state store (§18 G13): one node with the real 111d, the real 111-agent and a stub model; a veth
# to one LAN client for the off-loopback requests (a paired session off loopback, 403 loopback_only)
L8_G13_VETH=l8g13v
L8_G13_VETH_PEER=l8g13p
L8_G13_NET=10.111.83.0/24
L8_G13_IP=10.111.83.11
L8_G13_PEER_IP=10.111.83.1

# ---- G14 the budget (§18 G14): one node whose root is a small tmpfs mounted inside the user namespace (its size is
# the filling row's); a veth to one LAN client
L8_G14_VETH=l8g14v
L8_G14_VETH_PEER=l8g14p
L8_G14_NET=10.111.84.0/24
L8_G14_IP=10.111.84.11
L8_G14_PEER_IP=10.111.84.1

# ---- G15 datasets (§18 G15): hubs H and H2 and a member M on one bridge, and the stub mirror on the same bridge
L8_G15_BR=l8g15br0
L8_G15_NET=10.111.85.0/24
L8_G15_NODES="H H2 M MIRROR"
L8_G15_IP_H=10.111.85.10
L8_G15_IP_H2=10.111.85.12
L8_G15_IP_M=10.111.85.11
L8_G15_IP_MIRROR=10.111.85.20
L8_G15_VETH_H=l8g15h
L8_G15_VETH_H2=l8g15h2
L8_G15_VETH_M=l8g15m
L8_G15_VETH_MIRROR=l8g15s

# ---- G16 the encyclopedia (§18 G16): one node with the stub child (part A) or kiwix-serve (part B) on loopback; a
# veth to one LAN client for the panel listener
L8_G16_VETH=l8g16v
L8_G16_VETH_PEER=l8g16p
L8_G16_NET=10.111.86.0/24
L8_G16_IP=10.111.86.11
L8_G16_PEER_IP=10.111.86.1

# ---- G17 maps (§18 G17): one node; a veth to one LAN client (a request with no session off loopback is refused)
L8_G17_VETH=l8g17v
L8_G17_VETH_PEER=l8g17p
L8_G17_NET=10.111.87.0/24
L8_G17_IP=10.111.87.11
L8_G17_PEER_IP=10.111.87.1

# ---- G18 component pins from a hub (§18 G18): hub H and a member or provisioning host M on one bridge, M with no
# internet route
L8_G18_BR=l8g18br0
L8_G18_NET=10.111.88.0/24
L8_G18_NODES="H M"
L8_G18_IP_H=10.111.88.10
L8_G18_IP_M=10.111.88.11
L8_G18_VETH_H=l8g18h
L8_G18_VETH_M=l8g18m

# ---- `lib.sh --selftest`: the teardown, on processes, namespaces and a tmpfs of its own (its checks are single-quoted
# for `eval`, and some functions are called only through it)
# shellcheck disable=SC2016,SC2317
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  [ "${1:-}" = --selftest ] || { echo "usage: lib.sh --selftest (else source it)" >&2; exit 2; }
  if [ "${L8_SELFTEST_NS:-}" != 1 ]; then
    have_netns || { echo "lib selftest SKIPPED: no unprivileged netns"; exit 0; }
    L8_SELFTEST_NS=1 exec unshare -Urnm bash "$0" --selftest
  fi
  unset T111_RESULTS
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/l8-lib.XXXXXX") && l8_trap
  check() { # WHAT CMD...
    local what=$1
    shift
    "$@" && return 0
    printf 'selftest FAIL: %s\n' "$what" >&2
    l8_teardown
    kill "${strays[@]}" 2>/dev/null
    rm -rf "$tmp"
    exit 1
  }
  gone() { [ -z "$(l8_born "$1")" ]; }
  there() { [ -n "$(l8_born "$1")" ]; }
  strays=()

  l8_start "$tmp/log" bash -c 'sleep 1000 & echo $!; wait'
  parent=$L8_PID
  for ((i = 0; i < 100; i++)); do [ -s "$tmp/log" ] && break; sleep 0.05; done
  child=$(cat "$tmp/log")
  l8_stop "$parent"
  check "l8_stop ends the tree" eval 'gone "$parent" && gone "$child"'
  check "l8_stop forgets" eval '[ "${#L8_PIDS[@]}" = 0 ] && ! l8_stop "$parent"'

  # a tracked number now naming someone else's process
  sleep 1000 &
  other=$!
  strays+=("$other")
  l8_track "$other"
  L8_BORN[$other]=1
  l8_teardown
  check "a reused pid is left alone" there "$other"

  # a holder's number now naming a process in someone else's namespace
  check "l8_netns" l8_netns a
  holder=${L8_NS[a]}
  l8_start "$tmp/log" nsenter -t "$holder" -n -- sleep 1000
  inside=$L8_PID
  for ((i = 0; i < 100; i++)); do
    [ "$(readlink "/proc/$inside/ns/net")" = "${L8_NSID[a]}" ] && break
    sleep 0.05
  done
  L8_PIDS=() # as a process that left its parent: only the namespace names it
  unshare --net sleep 1000 &
  other=$!
  strays+=("$other")
  sleep 0.3
  kill "$holder"
  wait "$holder" 2>/dev/null
  L8_NS[a]=$other
  check "l8_in refuses a lost holder" eval '! l8_in a true 2>/dev/null'
  l8_teardown
  check "the sweep spares another netns" there "$other"
  check "the sweep ends what was in ours" gone "$inside"

  check "l8_tmpfs" l8_tmpfs "$tmp/m" 1m
  umount "$tmp/m"
  l8_teardown >"$tmp/out" 2>&1
  check "a mount already gone is silent" eval '[ ! -s "$tmp/out" ] && [ "$FAILS" = 0 ]'
  check "l8_tmpfs" l8_tmpfs "$tmp/m" 1m
  l8_umount "$tmp/m"
  check "l8_umount" eval '! mountpoint -q "$tmp/m" && [ "${#L8_MOUNTS[@]}" = 0 ]'

  check "l8_tmpfs" l8_tmpfs "$tmp/m" 1m
  out=$(umount() { return 1; }; l8_finish G0 2>&1)
  rc=$?
  check "a stuck mount fails the gate, verdict last" eval '[ "$rc" = 1 ] && [ "${out##*$'\''\n'\''}" = "G0: 1 FAIL" ]'
  out=$(umount() { return 1; }; exec 2>&1; trap l8_exit EXIT; exit 0)
  rc=$?
  check "a stuck mount fails an early exit" eval '[ "$rc" = 1 ]'

  kill "${strays[@]}" 2>/dev/null
  wait "${strays[@]}" 2>/dev/null
  l8_teardown
  rm -rf "$tmp"
  echo "lib selftest ok"
fi
