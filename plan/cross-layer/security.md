# Security: what was reviewed, what was found, what was done

Status: 🔨 one early review done (2026-12-25), its fixes landing one by one; two final reviews are owed before the merge to `main` (handoff, "Left,
in order"). This file holds what is **fixed**, with the attack and the proof. What is open is only counted here, because this repository is public: the
owner has those findings as files, and each is written up here in the commit that fixes it.

How a review runs: `plan/layers/9-evolution/runs/workflows/security.js` (one reviewer per threat on a pinned tree, then one skeptic who tries to refute
each finding). Who the attackers are: that file's head. A fix lands with a test that fails without it, an independent read-only review, and an as-built
note in the spec it changes.

## Early review, tree `2d45453` (2026-12-25): ten findings confirmed, one refuted

| # | Severity | What | State |
|---|---|---|---|
| S1 | high (two findings, one cause) | A small TOML text from outside could end the daemon or fill its memory | fixed 2026-12-25, `55eaf94` |
| S2 | high and low | A web page could act as the owner through a name a neighbour answers for; a second way to end a pairing from the LAN | fixed 2026-12-26 |
| S3 | high | Anybody who reached a node could take away its ability to meet anyone new, for good | fixed 2026-12-26 |
| – | three medium, two low | open | with the owner; next in the handoff's order |

### S1: every TOML text from outside is counted before it is parsed

The parser recurses per nesting level: an 800-byte playbook block ended a debug daemon and 1,611 bytes a release one; 1 MiB of dotted keys took 363 MB
before a manifest's signature was looked at. `util::toml_text` checks size, marks, nesting and dotted keys before every reader, a test refuses a parse
anywhere else in the crate, and `gen-manifest.py` writes no manifest that a node in the field would refuse. As built: `1-bootstrap/README.md`.

### S2: "on the node" is the peer and the name

**The attack.** The dashboard trusts a browser on the node's own machine without pairing, and decided that from the peer address alone. The `Host`
allowlist took `111.local` and every `111-<digits>.local`. Any device on the same LAN can answer mDNS for `111-7.local`, first with its own address to
serve a page, then with `127.0.0.1` (DNS rebinding). The page is then same-origin with the dashboard and comes from a loopback peer, so it had the
owner's rights: reading chats and contacts, sending, deciding proposals, pairing, settings. `http://111.localhost` had the same hole where the browser leaves that
name to a resolver that asks the network. It needed the owner's browser on the node's machine to open one link; a Termux node was never affected.

**Proven before the fix** in Chromium with its own local-network guard off (as other browsers have none, or a weaker one), on the
build of 2026-12-24 running as a real daemon in a network namespace: under all three names `GET /api/v1/status` and `/contacts` answered 200 and `PATCH /settings {"lan_enabled": true}` answered 200. With
that guard on, Chromium itself stopped the two `.local` names, not `111.localhost`. The name was mapped in the browser; no mDNS answer was forged.

**The fix.** One check, `auth::on_node`: a loopback peer **and** exactly one `Host` that nobody else can answer for (`127.0.0.1`, `[::1]`, `localhost`,
any port, so an `ssh -L` forward still works). It stands behind the trust, every loopback-only rule, the agent's bearer, panel tickets, and a storage
proposal's decision; the old peer-only check is gone, so nothing can call it by mistake. `.local` names are accepted only while LAN sharing is on, and are
then a LAN visitor. `http://111.localhost` stays the address to type and leads to `127.0.0.1` with a 308. Panels refuse `111.localhost`, so a panel session
opened under that name before the update is worth nothing to whoever answers it. Separately, a paired hub's contact is forgotten on the node only
(Layer 7 I15), in one step with the look for a pairing.

**After the fix,** the same page in the same browser: 401 on everything but the public `GET /auth/session` with LAN sharing on, 400 on everything with it
off, and under `111.localhost` no answer at all. The owner's three addresses all end on `http://127.0.0.1:11180/`, unpaired and trusted.

**Tests:** `dashboard_auth.rs` (`a_rebound_mdns_name_gets_no_loopback_trust`, `a_rebound_111_localhost_gets_no_loopback_trust`), `decision_store.rs`
(`a_quota_is_accepted_on_loopback_only`, under the rebound name too), `relay_pair.rs` (`a_paired_hubs_contact_is_forgotten_on_the_node_only`),
`api_v1_panels.rs`, `panels/guard.rs`, `fabric` unit tests in both crates, one check in `4-interface/verify/smoke.sh`.
**Gates on the landed tree (2026-12-26):** node111 `--lib` 1,412 and 15 suites that touch the dashboard, 0 failed; mesh111 all; clippy and fmt clean; the
interface's 2,189 tests and its budgets; `smoke.sh` GREEN (120), `panel-lint.sh` GREEN (142), G7 GREEN; `run.py --lint` GREEN. Not run: the three-node
smoke, the lab, and a forged mDNS answer from a second machine.

**Reviewed twice, independently.** The first review found the `111.localhost` half and a race in the pairing check; the second found the old panel sessions, a
missing test and a comment that read backwards. All five are answered.

**Changes for a person:** with LAN sharing off, `http://111.local` answers 400 (nothing announced that name then anyway). Preferences a browser kept for
`http://111.localhost` (the simple or advanced view, the sidebar) start fresh at `127.0.0.1`.

**Left as it is, by design:** over plain HTTP a neighbour who answers for `111.local` can show a companion browser a false page and take its session there.
That is the known cost of LAN sharing without TLS (Layer 4 §11; TLS is deferred).

### S3: a sender nobody knows leaves no record

**The attack.** A node keeps a small counter record for each peer, against replays, in a table of 1,024 places. A packet got its sender a record as
soon as its signature was right, before the node asked whether it knows that sender, and no record was ever removed. An identity costs nothing to
make. So about 1,100 packets from as many made-up identities filled the table, and from then on the node could neither hear nor answer anyone not
already in it: no new contact, no new member, no paired hub. Nothing was shown, a restart changed nothing, and deleting the file made it worse. It
took one device on the LAN while the hub role or LAN sharing is on, or one member of the same hub, who could do it to another member through its
mailbox. Wrong enrolment codes did the same, because a refusal is answered. Nothing could be read or forged this way, and peers already known went on
working.

**Proven on a real daemon,** debug builds in a network namespace; the attacker is a program of its own that knows the node's address and nothing else.
A new member with a right code is enrolled before the attack; then come 1,100 packets, made in a second or two:

| | The build before the fix | With the fix | The node the old build left, started with the fix |
|---|---|---|---|
| 1,100 first messages (258 KB) | the next member gets no answer, nor after a restart; 1,024 records | enrolled, and after a restart; 258 records | enrolled |
| 1,100 wrong enrolment codes (262 KB) | the same | enrolled, and after a restart; 2 records | enrolled |

**The fix.** A sender the node keeps nothing of gets no record, whatever it sends and is sent. Its record starts with the packet that files its
message request or enrols it, and only then is the connection its own, so a copy of a stranger's packet gains nothing. The first counter taken from a
known peer counts everything below it as seen, so nothing it sent as a stranger is fresh later. A full table drops whoever is neither a contact, a
pair, the home hub nor a pending request before it refuses a peer, and never uses a send counter twice; a node that was already filled recovers at its
next start. Requests never take a contact's place, and what a forgotten peer sent before stays a replay after it comes back. As built:
`5-messaging/README.md` §7.2, `2-identity/README.md` §13.1 (the note under A12).

**Tests:** `5-messaging/crates/mesh111/tests/strangers.rs` (made-up senders over `tcp-lan` and as mailbox items, wrong codes, a node filled before in
either way, a forgotten peer's old packets, a copy of a refused stranger's packet, a dismissed requester who writes again; on real listeners with the
real counter store), and in `counters.rs` a random-order test that no send counter ever comes back. Every part of the fix was switched off once, and a
test failed each time.
**Gates on the landed tree:** every test of `id111` and `mesh111` (657), `111d`'s unit tests (1,412) and the 18 suites that touch messaging, pairing,
the carriers and the node's stores, clippy and fmt, the seam map's lint and its unit suite (395), `4-interface/verify/smoke.sh`, the three-node smoke,
and the paired hubs over TLS (`7-relay/verify/forward.sh`, items 1 to 5). The lab was not run: it needs a release build (the handoff's item 3). The
three-node smoke is red now and then for a fault that is older than this fix and is the handoff's item 2 (`fix-receipt`): a hub killed while a receipt
is on its way loses the receipt, so the sender's message stays "relayed"; the message itself arrives once.

**Reviewed twice by the same independent reader.** The first pass found the attack closed and two regressions of the fix: a packet refused while its
sender was a stranger was fresh again after the sender enrolled, and somebody whose request was dismissed and who wrote again was not answered on that
connection. The second pass found three rare ways into the first of them (a cut followed by an orderly stop, a peer that is a stranger once more, a
commit that failed). All five are fixed, each with a test that failed before.

**Left as it is:** a node serves at most 1,024 peers it knows (contacts, members, pairs); a hub with more cannot answer the next one. A packet refused
while its sender was a stranger can take one connection if it is replayed after the owner added that sender by card and before the sender's own first
packet; what is pushed there is sealed to the sender. Both are in the note in `2-identity/README.md`, for the owner.
