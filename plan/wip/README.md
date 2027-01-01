# plan/wip — rows started and not landed

One patch per item that was in work when the usage limit of 2026-12-25 came (checked on 2027-01-01: each patch is its lane, byte for byte). Each applies to the commit named as its base:
`git worktree add ../w <base> && git -C ../w apply --index "$PWD/plan/wip/<item>.patch"`, then merge the branch head into it. Beside it,
where a review was done, `<item>.findings.json` holds what the fix pass still has to answer, and `<item>.report.md` the author's own account
of it (criteria, checks run, deviations, open questions; `$SP` is a scratch directory of the session that wrote it). **Do not start one over:** read the patch,
keep what is right, finish it. An item that lands deletes its files here in the same commit. The order of work is the handoff's
"Left, in order"; one item at a time (`AGENTS.md`).

| Item | What | Base | Where it stands |
|---|---|---|---|
| `fix-floor` | The Raspberry Pi floor: fewer idle writes and wakeups | `e234aa7` | author's pass cut; no review yet; the brief is its findings file |
| `fix-oldcopy` | An update after a second `111 install` can put weeks-old stores back | none | not started, no patch: the finding with its direction is `fix-oldcopy.findings.json` |
| `lab-S3` | Lab scenarios S3, S4, S6, S7 and their library | `0e098c8` | S6 and S2 green; S3 can run again (`fix-carrier` landed on 2026-12-26), S7 waits for `fix-floor` |
| `L8-D18` | The integrity check after an unclean stop | `e234aa7` | built, reviewed (5 low, in the findings file); fix pass not started |
| `L8-L9` | The installer asks the home hub first | `939cc61` | built, reviewed (findings file); fix pass not started |
| `L8-D33` | The first copy of a dataset from its upstream | `e234aa7` | built, reviewed (4 low); fix pass begun in the last commit |
| `L8-D40` | The on-demand components runtime | `e234aa7` | built, reviewed (1 low); fix pass begun |
| `L9-D20` | The write-ahead journal of a repair | `e234aa7` | built, reviewed (findings file); fix pass not started |
| `L9-D23` | Tier-1 diagnosis | `e234aa7` | built; review not done |
| `L9-D16` | Folding the witness files of a dead process | `e234aa7` | author's pass cut |
| `L9-A8` | Three bridge actions in `device.propose` | `e234aa7` | author's pass cut |
| `LX-N1` | Contract routes, both directions | `7827b73` | author's pass cut early |
| `LX-N2-N11` | Agent fixtures held to the contract; prompts name real tools | `a8397f3` | author's pass cut near the end |

No security finding is here: this repository is public, and a finding appears with its landed fix (`plan/cross-layer/security.md`). None is open
(2026-12-26).

**Every item here was cut before 2026-12-26:** `auth::peer_is_loopback` and `auth::is_loopback` no longer exist. A handler takes the request's
`HeaderMap` as well and asks `auth::on_node(&headers, &ext)`; an internal request made for a decision carries the decider's `Host` on (as
`proposals.rs` `OnNode` does). A bare `.parse()` or `FromStr` import in a file that names toml types fails `nothing_else_in_the_crate_parses_toml`.

Also here: `hand-offs.md` (what landed rows leave to open ones: read it before a row) and `L7-V9/` (drafts for Layer 7's last row: the D33
lock amendment, the board summary, the ntfy smoke log).
