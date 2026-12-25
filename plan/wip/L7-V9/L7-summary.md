## Summary (append when done)

Layer 7 (Relay & Presence) is built to spec v1.0 (D32) with the amendments of `plan/DECISIONS.md` D33 ([DATE]). Every row above carries its as-built facts
and review verdicts. D12 (Chatmail) stays gated on the owner-run ntfy log.

**What was built, by wave (rows → commits).**
- **T0** `005a510`: the scaffold.
- **Wave 0, the foundations.** The ntfy reader and its stub server P1 `a553cf3`; KB entry P2 `0e36e87`. Updater trust L1 `4253197`, staging lock and origin
  list L2 `4cf8f5d`, the helper's own checks L3 `eb94950`. In `mesh111`: store V4 M1 `57af4bc`, hint TLV M2 `ef84094`, `forwarding` M3 `7746eef`, custody
  forwarding M4 `841d90a` with M4b `6516032`, M4c `19df20b`, M4d `07bd41a`, M4e and M4f `e733307`, M4g `51c954a`, store v5 M1b `4b9e521` and M1c
  `4209e32`, the stream seam M6 `22de995`, the Layer 5 text M7 `ad3d270`. Pair records and the home hub's rebuild M5 `ca4c514`, M5b `0f822e5`, M5c
  `db7ee22` + `bfbb33d`. Settings D1 `1616fc1`; the contract C1 `d2a0792`.
- **Wave 1, the daemon and the surfaces.** Presence D2 `d0dfac2` + `28826cd`; the gateway state and no probe D3 `77ffb2c`; address events D4 `71af200`, D4b
  `18282f7`, D3b and D4c `0c97780` + `8b3cf02`; TLS links D5 `2fabf61` + `f4fabe7`, D5b `241f21c`; pairing D6 `ffc1419`, D6b `1255338`, D6c `749d6e6`, D6d
  `bb16d19`; the hub as origin D7 `59ca8d2` + `ee7714a`, D5c `96ed081`; discovery D8 `2a9968f` + `cfc2b74`; the registry D9 `69fe904`; settings routes and
  consent D10 `d2849c4`. UI: radar U1 `00a0ac9`, `/settings/l7` U2 `a9e201b`, forwarding and gateway texts U3 `6645152`. Agent tools A1 `443cf66`, A1b
  `c45acc4`. Layer texts K1 `dd6b8f2`, K2 `d1eb908`.
- **Wave 2.** The carrier in 5A and 5B D11 `7bd45e1`; `111 update --from` and updates over a hub L4 `1777a24`; the no-timer gate V1 `e3607c6`; KB K3
  `256c657`; licensing K4 `6f1a3cc`.
- **Wave 3.** The harnesses V2 `0717b14`, V3 `2374dd3`, V4 `865f9b6` + `4201d54`, V5 `aecb081`, V6 `b8300de`; zero weight V7 `26e5d7c`; CI V8 `f0b5737` (run
  76 on `f4fabe7`, four jobs green); the integrated review V10 `30f69b6`.

**Gates.** Run by the lead on 2026-12-24, debug build of `0e098c8`, this box; the lock run on the lock tree is [PENDING], since Layer 7 code changed after it.
- G8 `presence.sh` GREEN 143 · G9 `forward.sh` GREEN 95 (old hub built from `561cb5e`) · G10 `carrier.sh` GREEN 152, the real-server items skipped (no ntfy
  release here) · G11 `tls.sh` GREEN 54, the OpenSSL peer skipped (3.0.13, 3.2 needed) · G12 `origin.sh`: 6 FAIL on the first run, one real defect
  (below), then GREEN 83 with the fix `aa0bd7a` · Layer 6 G1 `bridge.sh` GREEN 131.
- G7 `idle.sh` GREEN on 2026-11-16 (V1, V7): outbound 0, listeners equal to the Layer 6 baseline; the lock run is [PENDING].
- [PENDING]: `1-bootstrap/scripts/check.sh`, `5-messaging/scripts/check.sh`, id111, `3-intelligence/scripts/check.sh`, `pnpm check`, `smoke.sh` ×2,
  `panel-lint.sh`, the other Layer 6 gates, `build.py --check`, `gen-notices.py --check`, and G10 again with the retry rule [LANDING].

**Defects the gates and the row reviews found, fixed.** `updates.check_internet` was handed to nothing (G7; `1777a24`) · a node without pins answered a TLS
client in clear (G11; `f4fabe7`) · `HEAD /origin/v1/*` answered 200 (G12; `ee7714a`) · a rename loop in mdns-sd (G8; `cfc2b74`) · a new member did not ask its
hub for the release (G12; `aa0bd7a`) · a custody put scanned the whole table (`4b9e521`). From the lab: two power cuts of a hub in a row left its members deaf
(S4; `fcb0c6f`) · a gateway sent nothing after a 429, a 5xx or an outage, and a refused token ended messages (S3; [LANDING]).

**Integrated review (V10): sixteen confirmed findings, none critical or major.** Fixed: a replayed announce could move the home hub's address (`a172ee5`) ·
a new ntfy server kept the old token (`047a465`) · bytes read did not count in the metered window (`1d7b1c3`) · a bundle with neither key nor address paired
plain without the warning (`f66239f`) · four texts promised more than the relay does (`92d6a27`) · the carrier ignored a hub role change (`940b0c6`) · a
dropped 5B stream kept its thread (`6c88896`) · a put could stay in a pair's window, and a connection that answered nothing was held (`de6ef3f`, `69153fb`) ·
an unpairing or a forgotten hub came back after a failed write (`0f4b3e5`, `84e643b`) · a lost row end was never written (`826d929`) · a hub whose admission
failed never served the release it runs (`2a831c6`) · an unreadable `relay.json` was written over (`dace5a1`). Left to V9: the idle-wakeup baseline and the
Pi-floor table.

**The Pi floor.** Measured on debug builds; the release figures of the table above are [PENDING]. With every Layer 7 switch off: outbound 0, listeners
unchanged, one netlink socket (D4), 404 wakeups a minute (V7; 618–685 before D3 removed the probe). Per pair: 3 to 4 connections for 2 pairs, 100 B of
keepalive each way a minute (V3), no measurable change in wakeups (456 and 455 a minute); a TLS session holds about 17 KB for both ends (D5b). A 5A flush adds
0.9 MB of RSS; 5B holds one thread and one connection (D11). `baseline-wakeups.txt`: [PENDING].

**Follow-ups, not blocking.** Two connections per pair where reachability is not shown (D6) · which timers make up the idle wakeups · the first trigger of the
mdns-sd rename loop, and its upstream bugs (D8) · a `dirty` mark the relay frame can lose, not reproduced (D6d) · a 437 B frame not traced (V3) · the OpenSSL
step of G11 (V5) · G12 cannot run a release binary, its fixtures are signed with the test key (V6) · `gen-manifest.py --keychain-gen` writes a chain the
parser refuses (L1) · the spec's line citations into the Layer 1 and Layer 2 specs predate `fa4ec99` (K1) · the additive candidates listed in D33.

**External gates (owner, network, hardware):** the list above this summary, unchanged. The owner's questions are in D33, "Open at the lock".
