Points of the D33 draft agent (2026-12-25), to settle at V9:
- 7-relay/README.md:12 "Nothing here is built", D33 note "open"; 5-messaging/README.md:453-460 (§10.3) lacks a store v5 line.
- 7-relay/README.md:585 401/403 Rejected -> carrier lane amends §5.9, G10, §16 (back-off numbers 5 s-60 s, 60 s-15 min not in D33).
- gate logs are of 0e098c8 (G12 aa0bd7a): re-run G8-G12, G1 on the lock tree. REQUIRE_NTFY=1 not possible here? (the lab has an ntfy image)
- board: :127 V10 finding 10 not fixed until V9; :74 D2 "not ✅: finding 4 waits for D33" -> ruling: a recorded deviation; :63 M5b commit cell %s = 0f822e5; :45 P1 401/403 Retry vs criteria; :83 D8 12->2 wakeups/min, :119 V2 0 in 30 s, table 0; idle wakeups 114 expected / 404 V7 / 436 handoff (debug): UNEXPLAINED, measure on release, explain; :120 3-4 connections for 2 pairs, table 1.
- DECISIONS :670ff question (4) stale since 7a87c46; :667 bullet stale; G9 old hub 561cb5e vs tag checkpoint-layer-6 4689dbf.
- superseded row text: D11 role change (V10 f6), M5 handshake named it (f0), D5 peek only with a pin (f4fabe7).
- rulings: V10 severities: say "seven medium" as the findings file; attributed_at stays item 10; minor ones left out go in one line; 5A UI wording -> Pending.
