#!/usr/bin/env bash
# 9-evolution/verify/lib.sh — shared names for the Layer 9 gate scripts (spec §20 "Gate homes").
#
# Sourced; run only as `lib.sh --selftest` (inside `unshare -Urnm`). It sources 8-storage/verify/lib.sh, and through it
# 6-transport/verify/lib.sh (ok/note/fail/skip_or_fail/have_netns/finish and the REQUIRE_<GATE> + SKIPPED convention)
# and 6-transport/verify/root.sh (the scratch NODE111_ROOT helpers), then names the netns, veth, address and port
# names the §20 gates use, so G19–G25 never invent their own, the seam-led result lines, the netns socket log and the
# stub model's install. Sourcing this file creates no namespace, link, mount, process or file and sets no trap.
# Every harness calls l8_trap, starts what it starts through l8_start, l8_netns and l8_tmpfs (so the trap ends it and
# removes its netns), ends with l8_finish <GATE> and runs alone, never beside a 6-transport/verify/, 7-relay/verify/
# or 8-storage/verify/ harness (AGENTS.md, Linux hygiene; 9-evolution/TASKS.md box rules).
#
# Addresses: one private /24 per gate, 10.111.91.0/24 (G19) to 10.111.97.0/24 (G25), §20's 10.111.9x.0/24 (RFC 1918;
# clear of Layer 7's 10.111.7x, 10.111.80 and 10.111.89 blocks and Layer 8's 10.111.83 to 10.111.88). The values are
# T0 defaults; the row that fills a gate (V3–V9) may change its own block.
# shellcheck disable=SC2034
L9_VERIFY=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
L9_OS=$(cd "$L9_VERIFY/../.." && pwd)
# shellcheck source=8-storage/verify/lib.sh
. "$L9_OS/8-storage/verify/lib.sh"

L9_LOGS=$L9_VERIFY/logs       # harness logs (the 7-relay/verify/logs/ precedent)
L9_TAPES=$L9_VERIFY/tapes     # recorded tapes: applier-l6/ (row P1, G20 (1)), the Layer 8 frames (row P2, G22 (6)),
#                               model/ (row V2: the stub model's recorded completions)
L9_VECTORS=$L9_VERIFY/vectors # known-answer vectors: fix-v1.json (row D7, G22 (1))

# ---- ports (the daemon's and its children's own; the stub model's own is ours to pick)
L9_PORT_DASH=11180       # dashboard + /api/v1 (N/dashboard/mod.rs DEFAULT_PORT): /api/v1/repairs*, the decision route;
#                          G24 (2): no connection to it from opencode
L9_PORT_MODEL=11181      # the model child (N/intelligence.rs MODEL_PORT): stub-model.py sitting at current/bin/llama-server
#                          serves here (G21; G23 on H)
L9_PORT_AGENT=11182      # the real 111-agent (N/intelligence.rs AGENT_PORT): the loopback task API T1 uses (G21, G23-G25)
L9_PORT_FABRIC=11183     # tcp-lan fabric listener: fixes and delegations between nodes (G22, G23)
L9_PORT_STUB_MODEL=11480 # stub-model.py when a harness starts it itself rather than as the model child (row V2's pick)

# ---- G19 the observer (§20 G19): one node with the real 111d, a real supervised stub child and the real agent off;
# loopback plus a veth with no default route (7-relay/verify/idle.sh's shape: the G7 phase, row V10, starts its own idle
# 111d here and compares against it)
L9_G19_VETH=l9g19v
L9_G19_VETH_PEER=l9g19p
L9_G19_NET=10.111.91.0/24
L9_G19_IP=10.111.91.11
L9_G19_PEER_IP=10.111.91.1

# ---- G20 the engine (§20 G20): one node with G1's bridge stubs (NODE111_BRIDGE_STUBS, debug builds) and G5's device
# fakes (6-transport/verify/devices.sh); a veth to one LAN client for the off-loopback requests (item (4): a confirm
# from another session; item (9): an accept from a non-loopback session, 403 loopback_only)
L9_G20_VETH=l9g20v
L9_G20_VETH_PEER=l9g20p
L9_G20_NET=10.111.92.0/24
L9_G20_IP=10.111.92.11
L9_G20_PEER_IP=10.111.92.1

# ---- G21 diagnosis (§20 G21): one node with the real agent and stub-model.py as the model child; loopback plus a veth
# with no route off the node; the harness gives the socket log one to see such a request by (l9_socklog; item (11))
L9_G21_VETH=l9g21v
L9_G21_VETH_PEER=l9g21p
L9_G21_NET=10.111.93.0/24
L9_G21_IP=10.111.93.11
L9_G21_PEER_IP=10.111.93.1

# ---- G22 sharing fixes (§20 G22): nodes A and B and hub H on one bridge over tcp-lan; item (11) runs on Layer 7's G9
# topology, whose names are 7-relay/verify/lib.sh's L7_G9_* (row V6 builds it through this file)
L9_G22_BR=l9g22br0
L9_G22_NET=10.111.94.0/24
L9_G22_NODES="H A B"
L9_G22_IP_H=10.111.94.10
L9_G22_IP_A=10.111.94.11
L9_G22_IP_B=10.111.94.12
L9_G22_VETH_H=l9g22h
L9_G22_VETH_A=l9g22a
L9_G22_VETH_B=l9g22b

# ---- G23 delegation (§20 G23): hub H and members M1, M2 on one bridge over tcp-lan; stub-model.py as H's model child
L9_G23_BR=l9g23br0
L9_G23_NET=10.111.95.0/24
L9_G23_NODES="H M1 M2"
L9_G23_IP_H=10.111.95.10
L9_G23_IP_M1=10.111.95.11
L9_G23_IP_M2=10.111.95.12
L9_G23_VETH_H=l9g23h
L9_G23_VETH_M1=l9g23m1
L9_G23_VETH_M2=l9g23m2

# ---- G24 code drafts (§20 G24): one hub with the real agent, the stub model and OPENCODE_BIN (a pinned opencode,
# fetched into the scratchpad only, never vendored); loopback plus a veth with no default route; a connection opencode
# makes to loopback shows in the netns socket log (item (2))
L9_G24_VETH=l9g24v
L9_G24_VETH_PEER=l9g24p
L9_G24_NET=10.111.96.0/24
L9_G24_IP=10.111.96.11
L9_G24_PEER_IP=10.111.96.1

# ---- G25 evolution (§20 G25): build.py fixtures and agent111 tests; items (2) and (4) start one node with the real
# agent and the stub model (a tampered share/agent/ file; "Draft a KB note" and a kb_draft accepted)
L9_G25_VETH=l9g25v
L9_G25_VETH_PEER=l9g25p
L9_G25_NET=10.111.97.0/24
L9_G25_IP=10.111.97.11
L9_G25_PEER_IP=10.111.97.1

# ---- result lines: each ok: and FAIL: line is led by its seam id (§20 "Seam ids"); the gate ends with
# `l8_finish <GATE>` and leaves early with `skip_or_fail <GATE> <reason>` (6-transport/verify/lib.sh)
l9_ok() { local seam=$1; shift; ok "[$seam] $*"; }
l9_fail() { local seam=$1; shift; fail "[$seam] $*"; }
l9_note() { local seam=$1; shift; note "[$seam] $*"; }

# ---- the stub model (row V2; its header names the tapes and the log)
L9_STUB_MODEL=$L9_VERIFY/stub-model.py
# l9_model_stub ROOT -> the two facts 111d checks before it supervises the model (N/intelligence.rs): the stub at
# ROOT/current/bin/llama-server and a .gguf under ROOT/models/current/. ROOT/current must exist (g6_make_root first:
# a directory made here would stand where its link goes). What is installed is a wrapper that fixes, at this call, the
# record to ROOT/stub-model.log (outside 111d's log ring) and the tapes to $STUB_MODEL_TAPES or the committed ones,
# so neither hangs on what 111d's child inherits.
l9_model_stub() {
  local root bin
  [ -d "$1/current" ] && root=$(cd "$1" && pwd) && bin=$root/current/bin/llama-server &&
    mkdir -p "${bin%/*}" "$root/models/current" && rm -f "$bin" &&
    printf '#!/usr/bin/env bash\nexec python3 -I -B %q --log %q --tapes %q "$@"\n' \
      "$L9_STUB_MODEL" "$root/stub-model.log" "${STUB_MODEL_TAPES:-$L9_TAPES/model}" >"$bin" &&
    chmod 755 "$bin" &&
    printf 'GGUF stub\n' >"$root/models/current/stub.gguf"
}

# ---- the socket log of a netns (G21 (11), G24 (2)): every TCP SYN and UDP datagram on any of its links, loopback
# included, one JSON line each: {"proto", "src", "sport", "dst", "dport", "if"}. It names no process. A connect() that
# no route allows leaves no packet: a gate that must see a try to leave the node needs a route for it to take.
# A kernel filter keeps only those two, so bulk data never fills the receive buffer (rmem_max clamps it).
L9_SOCKLOG_PY=$(cat <<'PY'
import ctypes, json, signal, socket, struct, sys, time

# classic BPF over the network header: IPv4/IPv6 TCP SYN without ACK, UDP, and IPv6 extension headers (parsed below)
LD_B, LD_B_X, LDX_IPLEN, AND, JA, JEQ, RET = 0x30, 0x50, 0xB1, 0x54, 0x05, 0x15, 0x06
CODE = [  # (op, k, jump-if-true, jump-if-false): a jump is a label, or None for the next line; a bare string labels
    (LD_B, 0), (AND, 0xF0), (JEQ, 0x40, "v4"), (JEQ, 0x60, "v6", "drop"),
    "v4", (LD_B, 9), (JEQ, 17, "keep"), (JEQ, 6, None, "drop"), (LDX_IPLEN, 0), (LD_B_X, 13), (JA, "flags"),
    "v6", (LD_B, 6), (JEQ, 17, "keep"), (JEQ, 0, "keep"), (JEQ, 43, "keep"), (JEQ, 60, "keep"),
    (JEQ, 6, None, "drop"), (LD_B, 53),
    "flags", (AND, 0x12), (JEQ, 2, "keep", "drop"),
    "keep", (RET, 128),
    "drop", (RET, 0),
]


def attach_filter(sock):
    at, code = {}, []
    for line in CODE:
        if isinstance(line, str):
            at[line] = len(code)
        else:
            code.append(line)
    program = b""
    for i, (op, k, *jumps) in enumerate(code):
        if op == JA:
            k = at[k] - i - 1
        jt, jf = ([at[x] - i - 1 if x else 0 for x in jumps] + [0, 0])[:2]
        program += struct.pack("HBBI", op, jt, jf, k)
    buf = ctypes.create_string_buffer(program)  # SO_ATTACH_FILTER: {length, pointer}
    sock.setsockopt(socket.SOL_SOCKET, 26, struct.pack("HP", len(program) // 8, ctypes.addressof(buf)))


s = socket.socket(socket.AF_PACKET, socket.SOCK_DGRAM, socket.htons(3))  # ETH_P_ALL: sent packets too
attach_filter(s)
s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 8 * 1024 * 1024)  # as much as rmem_max allows
out = open(sys.argv[1], "a", buffering=1)
stopping = []


def stop(*_):
    stopping.append(True)


def record(data, ifname, pkttype):
    if ifname == "lo" and pkttype == 4:  # loopback shows each packet twice; keep the arriving one
        return
    if len(data) >= 20 and data[0] >> 4 == 4:
        head, proto = (data[0] & 15) * 4, data[9]
        if struct.unpack("!H", data[6:8])[0] & 0x1FFF:
            return
        family, src, dst = socket.AF_INET, data[12:16], data[16:20]
    elif len(data) >= 40 and data[0] >> 4 == 6:
        head, proto = 40, data[6]
        while proto in (0, 43, 60) and len(data) >= head + 8:
            proto, head = data[head], head + (data[head + 1] + 1) * 8
        family, src, dst = socket.AF_INET6, data[8:24], data[24:40]
    else:
        return
    if proto == 6 and len(data) >= head + 14 and data[head + 13] & 0x12 == 2:
        name = "tcp"
    elif proto == 17 and len(data) >= head + 4:
        name = "udp"
    else:
        return
    sport, dport = struct.unpack("!HH", data[head : head + 4])
    entry = {"proto": name, "src": socket.inet_ntop(family, src), "sport": sport}
    entry.update({"dst": socket.inet_ntop(family, dst), "dport": dport, "if": ifname})
    out.write(json.dumps(entry) + "\n")


signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)
s.settimeout(0.1)
out.write('{"ready": true}\n')


def take():
    data, address = s.recvfrom(65535)
    record(data, address[0], address[2])


while not stopping:
    try:
        take()
    except socket.timeout:
        pass
# what was queued when the signal came is read before the end line; a queue that never empties leaves no end line
s.setblocking(False)
deadline = time.monotonic() + 3
while time.monotonic() < deadline:
    try:
        take()
    except BlockingIOError:
        drops = struct.unpack("II", s.getsockopt(263, 6, 8))[1]  # SOL_PACKET, PACKET_STATISTICS
        out.write(json.dumps({"end": True, "drops": drops}) + "\n")
        break
PY
)
declare -A L9_SOCKLOG=() # log file -> the logger's pid
# l9_socklog FILE [NETNS] -> log this netns (or an l8_netns one) into a new FILE; returns once it is listening
l9_socklog() {
  local i in=()
  [ -z "${2:-}" ] || in=(nsenter -t "${L8_NS[$2]:?no netns $2}" -n --)
  : >"$1" || return 1
  l8_start "$1.err" "${in[@]}" python3 -I -B -c "$L9_SOCKLOG_PY" "$1"
  L9_SOCKLOG[$1]=$L8_PID
  for ((i = 0; i < 100; i++)); do
    grep -q '"ready"' "$1" && return 0
    l8_alive "$L8_PID" "${L8_BORN[$L8_PID]:-}" || break
    sleep 0.05
  done
  return 1
}
# l9_to FILE PORT -> the log's lines that went to PORT (none: status 1), after the logger had a moment to catch up
l9_to() {
  sleep 0.2
  grep -E "\"dport\": $2[,}]" "$1"
}
# l9_socklog_stop FILE -> the logger ended; status 1 unless it says it missed nothing, so an empty log means silence
l9_socklog_stop() {
  sleep 0.2
  l8_stop "${L9_SOCKLOG[$1]:-none}" || return 1
  grep -q '"end": true, "drops": 0}' "$1"
}

# ---- `lib.sh --selftest`: the socket log, the stub model's install and the result lines, on namespaces of its own
# (the checks are single-quoted for `eval`)
# shellcheck disable=SC2016,SC2317
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  [ "${1:-}" = --selftest ] || { echo "usage: lib.sh --selftest (else source it)" >&2; exit 2; }
  if [ "${L9_SELFTEST_NS:-}" != 1 ]; then
    have_netns || { echo "lib selftest SKIPPED: no unprivileged netns"; exit 0; }
    L9_SELFTEST_NS=1 exec unshare -Urnm bash "$0" --selftest
  fi
  unset T111_RESULTS
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/l9-lib.XXXXXX") && l8_trap
  check() { # WHAT CMD...
    local what=$1
    shift
    "$@" && return 0
    printf 'selftest FAIL: %s\n' "$what" >&2
    l8_teardown
    rm -rf "$tmp"
    exit 1
  }
  send() { # HOST PORT: a UDP datagram and a TCP try
    python3 -I -B -c 'import socket, sys
to = (sys.argv[1], int(sys.argv[2]))
socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b"x", to)
socket.socket().connect_ex(to)' "$1" "$2"
  }
  check "sourced under set -eu" bash -euc '. "$1"' _ "$0"
  ip link set lo up
  check "l9_socklog" l9_socklog "$tmp/log"
  send 127.0.0.1 9
  send 127.0.0.1 90
  check "a SYN and a datagram, once each, of that port alone" eval '[ "$(l9_to "$tmp/log" 9 | grep -c .)" = 2 ]'
  check "both protocols" eval 'grep -q "\"tcp\"" "$tmp/log" && grep -q "\"udp\"" "$tmp/log"'
  # IPv6 frames written to the link itself, so a box without IPv6 checks the filter's side of it too: a SYN, a
  # datagram and an ACK (dropped)
  check "IPv6 frames sent" python3 -I -B -c 'import socket, struct
s, one = socket.socket(socket.AF_PACKET, socket.SOCK_DGRAM), bytes(15) + b"\x01"
for proto, rest in ((6, struct.pack("!HHIIBBHHH", 1, 11, 0, 0, 0x50, 2, 0, 0, 0)),
                    (17, struct.pack("!HHHH", 1, 11, 8, 0)),
                    (6, struct.pack("!HHIIBBHHH", 1, 11, 0, 0, 0x50, 16, 0, 0, 0))):
    s.sendto(struct.pack("!IHBB", 6 << 28, len(rest), proto, 64) + one + one + rest, ("lo", 0x86DD))'
  check "IPv6 too: the SYN and the datagram" eval '[ "$(l9_to "$tmp/log" 11 | grep -c "\"::1\"")" = 2 ]'
  check "l9_socklog for bulk" l9_socklog "$tmp/bulk"
  kill -STOP "${L9_SOCKLOG[$tmp/bulk]}"
  check "32 MiB over loopback" python3 -I -B -c 'import socket, threading
server = socket.create_server(("127.0.0.1", 12))
def drain():
    peer = server.accept()[0]
    while peer.recv(1 << 16):
        pass
reader = threading.Thread(target=drain)
reader.start()
with socket.create_connection(("127.0.0.1", 12)) as c:
    c.sendall(bytes(32 << 20))
reader.join()'
  kill -CONT "${L9_SOCKLOG[$tmp/bulk]}"
  check "bulk data is never charged to the buffer" l9_socklog_stop "$tmp/bulk"
  check "and its SYN is there" eval 'l9_to "$tmp/bulk" 12 >/dev/null'
  check "l9_socklog to stop" l9_socklog "$tmp/late"
  kill -STOP "${L9_SOCKLOG[$tmp/late]}"
  send 127.0.0.1 13
  kill -TERM "${L9_SOCKLOG[$tmp/late]}" && kill -CONT "${L9_SOCKLOG[$tmp/late]}"
  check "stop with packets still queued" l9_socklog_stop "$tmp/late"
  check "they were read first" eval '[ "$(l9_to "$tmp/late" 13 | grep -c .)" = 2 ]'
  logger=${L9_SOCKLOG[$tmp/log]}
  check "l8_netns" l8_netns a
  l8_in a ip link set lo up
  check "l9_socklog in a netns" l9_socklog "$tmp/a" a
  l8_in a bash -c "$(declare -f send); send 127.0.0.1 10"
  check "its own traffic" eval 'l9_to "$tmp/a" 10 >/dev/null'
  check "not the outer one's" eval '! l9_to "$tmp/log" 10 >/dev/null'
  check "stop says nothing was missed" l9_socklog_stop "$tmp/log"
  check "stopped" eval '! l8_alive "$logger" "$(l8_born "$logger")"'
  check "a log cut short is not silence" eval 'kill -KILL "${L9_SOCKLOG[$tmp/a]}" && { wait "${L9_SOCKLOG[$tmp/a]}" 2>/dev/null; ! l9_socklog_stop "$tmp/a"; }'

  check "no root yet: nothing made" eval '! l9_model_stub "$tmp/root" && [ ! -e "$tmp/root" ]'
  g6_make_root "$tmp/root" ''
  mkdir "$tmp/tapes"
  printf '{"match": {"contains": ["own tape"]}, "reply": {"content": "mine"}}\n' >"$tmp/tapes/own.json"
  ln -s "$tmp/victim" "$tmp/root/current/bin/llama-server"
  : >"$tmp/victim"
  STUB_MODEL_TAPES="$tmp/tapes:$L9_TAPES/model" check "l9_model_stub" l9_model_stub "$tmp/root"
  check "a link there is replaced, not written through" eval '[ ! -s "$tmp/victim" ]'
  check "the two facts 111d checks" eval '[ -x "$tmp/root/releases/$G6_VER/bin/llama-server" ] && [ -L "$tmp/root/current" ] && [ -f "$tmp/root/models/current/stub.gguf" ]'
  l8_start "$tmp/model.log" "$tmp/root/current/bin/llama-server" --model "$tmp/root/models/current/stub.gguf" \
    --host 127.0.0.1 --port "$L9_PORT_MODEL"
  check "the installed stub answers from its committed tapes" python3 -I -B -c 'import http.client, sys, time
for _ in range(100):
    try:
        c = http.client.HTTPConnection("127.0.0.1", int(sys.argv[1]), timeout=5)
        c.request("POST", "/v1/chat/completions", "{\"messages\":[{\"role\":\"user\",\"content\":\"111 stub ping\"}]}")
        sys.exit("pong" not in c.getresponse().read().decode())
    except ConnectionRefusedError:
        time.sleep(0.05)
sys.exit(1)' "$L9_PORT_MODEL"
  check "with the tapes of the install, none in its environment" python3 -I -B -c 'import http.client, sys
c = http.client.HTTPConnection("127.0.0.1", int(sys.argv[1]), timeout=5)
c.request("POST", "/v1/chat/completions", "{\"messages\":[{\"role\":\"user\",\"content\":\"own tape\"}]}")
sys.exit("mine" not in c.getresponse().read().decode())' "$L9_PORT_MODEL"
  check "the record is outside 111d's ring, not on stdout" eval 'grep -q "own tape" "$tmp/root/stub-model.log" && ! grep -q "own tape" "$tmp/model.log"'

  out=$(l9_ok L1-X:pi-floor up 2>&1; l9_fail L1-X:pi-floor down 2>&1; l9_note L1-X:pi-floor n)
  check "the seam leads each line" eval '[ "$out" = "ok: [L1-X:pi-floor] up
FAIL: [L1-X:pi-floor] down
note: [L1-X:pi-floor] n" ]'

  l8_teardown
  check "teardown left nothing" eval '[ -z "$(jobs -rp)" ]'
  rm -rf "$tmp"
  echo "lib selftest ok"
fi
