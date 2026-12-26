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
| S4 | medium, and high for what its review found | A wrong clock after an update rolled a healthy release back, data and all; a release that hung at its start called itself healthy | fixed 2026-12-26 |
| S5 | medium | A neighbour could make a hub spend its owner's data plan on checks, without end | fixed 2026-12-26 |
| S6 | medium | A server that says one line and hangs up was redialled twice a second, and most of what that cost was not counted | fixed 2026-12-26 |
| S7 | low | Any local user could make `111 install` hang for good, and the daemon's start fail, by holding one lock | fixed 2026-12-26 |
| S8 | low | A home hub, or who answers in its place, could make a member download a wrong release again and again | fixed 2026-12-26 |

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
three-node smoke was red now and then for a fault older than this fix: a hub killed while a receipt is on its way loses the receipt, so the sender's
message stays "relayed"; the message itself arrives once. Ended on 2026-12-26 (`5-messaging/README.md` §9).

**Reviewed twice by the same independent reader.** The first pass found the attack closed and two regressions of the fix: a packet refused while its
sender was a stranger was fresh again after the sender enrolled, and somebody whose request was dismissed and who wrote again was not answered on that
connection. The second pass found three rare ways into the first of them (a cut followed by an orderly stop, a peer that is a stranger once more, a
commit that failed). All five are fixed, each with a test that failed before.

**Left as it is:** a node serves at most 1,024 peers it knows (contacts, members, pairs); a hub with more cannot answer the next one. A packet refused
while its sender was a stranger can take one connection if it is replayed after the owner added that sender by card and before the sender's own first
packet; what is pushed there is sealed to the sender. Both are in the note in `2-identity/README.md`, for the owner.

### S4: an update is judged on a clock nobody can set

**The attack.** After an update a release is on probation for ten minutes: its daemon says "healthy" after 60 s, a root helper writes that down, and a
root guard goes back to the release before if that never happened. The end of the ten minutes was a time on the wall clock. If that clock jumped
forward in the first minute or two, the helper threw the daemon's word away as too late, and the update stayed open for good. The next start, that day or
weeks later, then went back to the old release **and to the copies of the stores made before the update**; what was written since was set aside. It took
one false NTP answer on the LAN at the right moment, or no attacker at all: a Raspberry Pi without a clock chip that finds the time a minute after its start, or a
laptop that slept.

**Proven on the real program,** the state of a node 70 s after its flip with the clock one day ahead, `111 update-helper` and then `111 update-guard`: the build before
the fix says "Nothing", then "probation expired unconfirmed" and goes back; with the fix the release is confirmed and stays.

**The fix.** The ten minutes are counted on the kernel's monotonic clock, which nobody sets; a new boot begins them again and is counted, and at the first start of
the fourth one after the flip the release has had its time. A word of health is never too late. It names the release it is about, so what one release says of
itself never confirms, or takes back, another one. As built: `1-bootstrap/README.md` (Probation), `src/probation.rs`.

**What the review found, all fixed.** The worst is older than this fix: the daemon began to watch its health before its stores were open, so a release that hung or
died in a long migration could call itself healthy after 60 s and was never taken back. It watches only once it serves now, and the compiler holds that
order. Four were edges of the first version: a waiting word held the guard off for ever, a power cut in the middle of the guard's revert was a new
chance for the release on half-restored stores, a helper cut in the middle of its revert was not asked again, and a directory in the place of the word pinned a
node to its old release. An update the helper refuses no longer keeps it from hearing the daemon.

**Tests:** `helper_guard.rs`, `full_disk.rs`, the unit tests of `probation.rs` and `update_guard.rs` (a revert cut at each of its steps and finished in the next boot).
Every part of the fix was switched off once, and a test failed each time.
**Gates on the landed tree:** `111d`'s unit tests (1,414) and the 12 suites that touch updates, the installer and the stores, clippy and fmt, the seam map's lint,
`4-interface/verify/smoke.sh` (120). The CI jobs run locally: all 61 test programs of `1-bootstrap` (2,239 tests), the messaging workspace with its musl
builds, the UI and the fast tier; red only in the two gate scripts a cloud session cannot run (the handoff's box notes). Not run: a real update under systemd; that is the lab's
scenario S5, not built yet (the handoff's item 5).

**Left as it is:** the ten minutes also pass while the service is stopped, so a release that is stopped by hand before it was confirmed, and started more than ten
minutes later, goes back. And a release whose daemon is healthy but whose own update helper never runs goes back at a start after twice the time, as it did
before: it could never be updated again.

### S5: a change of the network buys a check, not a stream of them

**The attack.** A hub with an internet carrier asks its server for messages whenever an address or a route changes. Such a change is nobody's secret: any
device on the LAN makes one with a router advertisement or a DHCP answer, as often as it likes. Each one became a TLS request to the owner's server two
seconds later, without a limit: some 40,000 a day, over what may be a phone's data plan, with the radio kept awake.

**The fix.** The first change is checked at once. The next ones wait: 5 s, twice as long after each check that cost traffic for nothing, at most 15 minutes, and
half as long after one that moved a message. A day of changes in any rhythm is at most about 170 checks. The last change of a burst is always checked;
what a person asks for and a message to send never wait. As built: `7-relay/README.md` §3.2, `daemon/pace.rs`.

### S6: a held stream earns its next connection, and every byte counts

**The attack.** In its second mode the carrier holds one connection open. One line from the server started its back-off over, so a server that sends a line
and hangs up, or anybody who can answer in its place on a plain `http://` address, was dialled again about twice a second for as long as it liked. And the
owner's daily cap for metered links did not see most of it: the bytes were estimates above TLS, so the handshake, whose size the server chooses, was not in
them.

**The fix.** The back-off goes from 0.5 s to 60 s and is counted from the start of one connection to the start of the next; only a connection that lasted
ten minutes starts it over. The bytes are counted at the sockets, both ways, TLS included, for both modes, and a connection stops in the middle when
the cap is reached: the count is exact to the byte in the test. As built: `7-relay/README.md` §6.2, §12.

**What the two reviews found, all fixed.** In the new code: a held stream went on over a metered link whose cap was spent, because the check that would have
stopped it was waiting; a link that comes back after ten seconds waited up to 15 minutes, and still did, after the first repair, when the check before it
hung instead of failing at once; a connection cut every 50 s by a proxy was up less than half the time. Older: what had passed over a free link was charged
to the metered one the node moved to, which could close it for a day; a server that sends a byte of its TLS handshake now and then held up every check of the hub for good, "Check now" included (the request has an
end now, whatever happens below HTTP); and what a held stream had moved when it hit the cap was saved only with the next check, so a restart forgot it.

**After it landed** the next review read the last repairs too: bytes whose save failed (a full disk) when the route left the metered link were charged to nobody.
They stay with that link now, and so does what passes over another link until a save works: too much rather than too little.

**Tests of S5 and S6:** `carrier_flow.rs`, `carrier_ntfy.rs` and the unit tests of `pace.rs`, over real sockets. Every part was switched off once, and a test failed
each time. One thing is not shown live: this box's kernel has no IPv6, so the change of the network comes from the test, not from a router advertisement.
**Gates on the landed tree:** all 61 test programs of the node's workspace (2,249 tests), clippy, fmt, the cross-layer lint, the live smoke. Reviewed twice, read-only,
by the same independent reviewer; the repairs after the second look were read by the reviewers of S7 and S8.

**The same server, by another way (2026-12-26, fixed with the retry of what is owed).** Each message on the held stream made the hub post what it owed at once.
A server that refuses every post and writes rubbish on the stream got one new connection and up to 4 KB of body for each few bytes: 200 posts in 2.7 s in the
reviewer's test. While a post waits out its back-off, a message on the stream buys none now (`carrier_flow.rs`,
`five_b_a_delivery_buys_no_post_past_the_back_off`; it fails with the fix switched off).

### S7: neither the install nor the start waits for ever for a lock

**The attack.** The environment of the presence reader is built under a lock, and whoever wants to build waited for it without an end. Its file belongs to the
node's user and everybody could read it, which is enough to hold the lock. So any local user takes it and sleeps. `111 install` builds as root: it stood still
after it had switched to the new release and before it had written the services, set the ownership and restarted the daemon. And the daemon takes the
same lock before it says that it is ready: systemd ends such a start after 90 s, again and again. The lock has to be needed for this, as it is after an
update that changes the reader's packages.

**The fix.** The installer waits ten minutes and says so, the daemon five seconds; then the reader has no new environment, its service says why, and the install or the start goes
on. The next start tries again. Only the node's user can open the lock file now, and one that an earlier release made is closed to the others. An honest
build that takes long on a small machine no longer counts against the 90 s: the start asks systemd for more time while it runs.

**What the review found.** The first version stopped at the installer. The reviewer followed the lock one step further, to the daemon that the installer starts
next, and held it as a user with no rights: the install would have failed there instead. A second look found an honest case the repair made worse: a second
`111 install` that builds the missing environment left the running daemon without it. It restarts the daemon now.

**Shown on the real programs,** under a real systemd with the unit file as it ships and the lock held by another user: the daemon before the fix is ended after
90 s and started again, for good; the fixed one is `active (running)` after 7 s and says why the reader is off.

**Tests:** `daemon_presence_venv.rs` (a lock held for good, one let go in time, a lock file that is somebody else's by a second name) and the unit test of the
daemon's start in `daemon/mod.rs`; `install_flow.rs` for the restart. Every part was switched off once, and a test failed each time.

**What is left.** The limit is on the wait, not on the build: a `python3` or `pip` that hangs can hold a start for an hour, as any long start may.
**Gates on the landed tree:** the unit tests (1,419) and the five suites the change reaches (82 tests), clippy, fmt, the cross-layer lint. The full set ran with S8 only, and found
one test, of the daemon's start signals, that S7 should have changed with it (corrected in `4985929`). Reviewed twice,
read-only, by two reviewers; the repairs after the second look were tested and not reviewed a third time.

### S8: a link that comes and goes does not buy a download each time

**The attack.** A member asks its home hub for an update each time the link to it comes up. The update is signed, and a wrong one is never installed, but it was
downloaded in full before that was known: the hub, or a machine on the LAN that answers in its place on the plain `http://` address, serves the real, public
manifest of a newer release and zeros for the release itself, breaks the link, and is asked again seconds later. Tens of megabytes of traffic, memory and
hashing each time, for as long as it likes, on a phone too; and the hourly check of the internet, which could bring the real one, waits meanwhile.

**The fix.** The first link is checked at once, the next ones wait: two minutes, twice as long after each check, at most an hour, so at most about thirty checks a
day whatever the link does. A link that came up too soon is checked when its time has come, so nothing is missed; another hub that the owner chooses is asked at once.
A payload that is not the pinned one stands on the hub's record with the reason; a full disk of the node itself does not. As built: `7-relay/README.md` §9.3, `daemon/pace.rs`.

**What is left.** Some thirty wrong downloads a day are still possible for a hub that lies, over the local network only. To remember a refused release for good would
be stricter, and would lock out an honest hub after one damaged transfer.

**Tests:** the unit tests of `updater/hub.rs` and `pace.rs`, `updater_origin.rs` with a real fabric whose link is cut.Every part was switched off once, and a test failed each time.
**Gates on the landed tree:** all 61 test programs of the node's workspace (2,256 tests), clippy, fmt, the cross-layer lint, the live smoke. Reviewed twice, read-only,
by two reviewers: both found it sound to land, and their small points are fixed.
