# AGENTS.md

This repo (`os/`) is the operating layer of the 111network mesh OS: an offline-first, self-healing layer that turns any device into a mesh node — adopt proven projects, write custom glue only where nothing fits.

## Read first

- **Current state and what is left: `plan/HANDOFF-2026-11-15.md`** (the canonical state while it exists: read it right after this file).
- Layer folders are `N-<slug>` with `N` = the layer number (`0-knowledge`, `1-bootstrap`, `2-identity`, `3-intelligence`, `4-interface`, `5-messaging`, `6-transport` are built; `7-relay`, `8-storage` and `9-evolution` are building: Layer 7 in its last wave, Layers 8 and 9 with their T0 scaffolds and first rows committed); `plan/layers/` uses the same names.
- Knowledge-base navigation contract: `0-knowledge/AGENTS.md` — read it before querying `0-knowledge/`.
- Layer 0 (Knowledge Layer) spec: `0-knowledge/README.md` — locked; defines entry format, relations, status gates, indexes.
- Layer 1 (Bootstrap) spec: `1-bootstrap/README.md` — locked v2.2; the `111` binary, installer, daemon, updates.
- Layer 2 (Identity) spec: `2-identity/README.md` — locked v2; keyset, announces, backup/restore, agentic + transport hooks. Core crate: `2-identity/crates/id111`.
- Build process and task plan: `plan/INDEX.md` (layer status) · `plan/DECISIONS.md` (every decision + rejected alternatives) · `plan/EXECUTION.md` (build protocol). Per-layer build boards: `<layer>/TASKS.md`.
- Layer 3 (Local Intelligence) spec + as-built appendix: `3-intelligence/README.md`; build log/contracts: `3-intelligence/TASKS.md`.
- Layer 4 (Interface & Dashboard) spec: `4-interface/README.md` — locked v2; HTTP contract `4-interface/api/openapi.yaml` (conventions `4-interface/api/README.md`); build board `4-interface/TASKS.md`. The UI is `4-interface/ui`; the Rust side lives in `1-bootstrap/crates/node111/src/daemon/dashboard/`.
- Layer 5 (Messaging & Data) spec: `5-messaging/README.md` — locked v1.2 (D20); build board `5-messaging/TASKS.md`. Core crate: `5-messaging/crates/mesh111`. The daemon side (fabric, hosted panels, Meshtastic) lives in `1-bootstrap/crates/node111/src/daemon/{fabric,panels,meshtastic}/`; the presence sidecar is `5-messaging/sidecars/meshtastic-presence/`.
- Layer 7 (Relay & Presence) spec: `7-relay/README.md` — locked v1.0 (D30, D31, D32); build board `7-relay/TASKS.md`; plan `plan/layers/7-relay/` (`options.md`, `research/`, `review/`). Hub-side code lives in `1-bootstrap/crates/node111/src/daemon/` (relay, carrier, origin, registry modules) and the twelve additive Layer 5 amendments in `5-messaging/crates/mesh111`.
- Layer 8 (Storage & Shared State) spec: `8-storage/README.md` — locked v1.0 (D34, D38); building (T0 and the first Wave 0 rows committed); build board `8-storage/TASKS.md`; its code lives in `1-bootstrap/crates/node111/src/daemon/{state,storage,datasets}/` and `5-messaging/crates/mesh111` (keys, store); plan `plan/layers/8-storage/` (`options.md`, `research/`, `review/` with the triage, the two re-checks and `fix-map.md`).
- Layer 9 (Self-Healing & Evolution) spec: `9-evolution/README.md` — locked v1.0 (D35, D39); building (the early rows A1, D1, P1 and T0 committed); build board `9-evolution/TASKS.md`; its code lives in `1-bootstrap/crates/node111/src/daemon/heal/`; plan `plan/layers/9-evolution/` (`options.md`, `research/`, `review/` with the triage, `triage-check.md`, the two re-checks and `fix-map.md`). Workflows for both layers' specs: `plan/layers/8-storage/runs/workflows/{spec,fix,amend,board}.js`, `plan/layers/9-evolution/runs/workflows/triage.js`.
- Cross-layer test system (D36, D37): `python3 -I -B verify/run.py --lint | --list | --matrix | --explain <id> | --changed [REF] | --scratch DIR --tier fast` (the seam map `verify/seams.toml`, the check catalog `verify/checks.toml`, the runner `verify/t111/`); plan and board: `plan/cross-layer/test-system/` (`options.md`, `matrix.md`, `TASKS.md`). It names the layer seam a failure belongs to; unit suite: `python3 -I -B -m unittest discover -s verify/tests -t .`. A red run or a red `cross-layer` CI job: read `verify/README.md`.
- Security: `plan/cross-layer/security.md` (what the reviews found, each fix with its attack and its proof). A route that is "on the node only" uses
  `auth::on_node` or the `LoopbackOnly` extractor, never the peer address alone. This repository is public: an open finding is counted there, never described.
- The lab (isolated, realistic): 111 installed by the one command on Debian, Fedora and Arch machines under a real systemd, on networks without a way out, then used as a mesh while machines, links and power misbehave: `verify/lab/README.md`; design and rules `plan/cross-layer/lab/design.md`. Needs root and docker; `python3 -I -B verify/lab/lab.py run [s1 …]`.
- Agent skills kept in the repo: `.claude/skills/` (`icm-architect`: design or audit a folder structure for agents; third-party, MIT: `LICENSING.md` §4).
- Licensing: our own license is `LICENSE.md` (GPL-3.0-or-later; contributions of any kind are appreciated). Third-party licensing and dependency boundaries (Reticulum is a separate service, never incorporated): `LICENSING.md` — update it when a dependency, vendored file, or pinned external program changes. Third-party notices and license texts: `THIRD-PARTY-NOTICES.md` — regenerate it when a lockfile changes.

## Working rules (merged from the former `CLAUDE.md`, 2026-10-19; `CLAUDE.md` now only includes this file)

- Plan lives in `plan/`: `README.md` (folder layout + conventions) · `INDEX.md` (status) · `DECISIONS.md` (log) ·
  `EXECUTION.md` (build protocol) · `layers/N-<slug>/` (per-layer research, options, review, runs). Read at session
  start, update as work lands. A handoff file (`plan/HANDOFF-<date>.md`) is the canonical state when one exists.
- Per layer: research (parallel scouts) → options brief → user decides → fable/opus adversarial review → build per
  `EXECUTION.md` (small tasks + checks, parallel subagents on disjoint files, lead runs checks / reads diffs / bounces,
  one commit per verified task).
- Models (Anthropic plan): sonnet build/docs/UI · opus Rust · fable review · haiku tiny. (Kimi roster: k3[1m] main ·
  k3-256k research/parallel · kimi-for-coding bulk.)
- `README.md` stays user-facing and general; deep specs live per layer in `<layer>/README.md`, tasks in
  `<layer>/TASKS.md`.
- Layer folders are `N-<slug>` with `N` = the layer number: `0-knowledge` … `9-evolution` (spec folders exist for all ten, all
  locked). `plan/layers/` uses the same names, all ten exist. Specs in `<N-slug>/README.md`, boards in
  `<N-slug>/TASKS.md`.
- Commit in this repo after every verified task. NEVER add Claude co-author or attribution lines.
- **This round runs in parallel (owner, 2027-01-01):** separate items may be built side by side in lanes of their own, each reviewed before it lands and
  landed by the lead one commit at a time. The next round asks the owner again; without their word the rule below holds.
- **One thing at a time (owner rule, 2026-12-25; it overrides "parallel" everywhere above and in `plan/EXECUTION.md`):** take the first
  open item of the handoff's "Left, in order", finish it (code, review, checks, commit, push), then start the next. No parallel lanes, no
  workflow that starts several agents; at most one subagent at a time, for the independent review of a Rust or security change or a piece of
  work that would fill the lead's context. More only when the owner asks for it again. Commit and push at every finished step, so a usage
  limit never costs work.
- **Usage quota: the stop at 50 % of the weekly quota is lifted (owner, 2027-01-01).** The rule of 2026-12-25 as it was, for when the owner sets it
  again: at most 50 % of the weekly quota, then stop. A session cannot read the weekly percentage, so it is
  never guessed: ask the owner for the figure on their usage page at the start of a session and after at most three landed items; at 50 %
  or more, stop at a clean point (everything pushed, the handoff current) and say so.
- **CI runs locally, not on GitHub (owner rule, 2026-12-26, until the owner says otherwise):** every commit message ends with the line
  `[skip ci]` (GitHub then starts no workflow for the push, the pull request or the merge that has it as its head), and nobody starts a run by
  hand. The same jobs (`.github/workflows/ci.yml`) run here before a push of finished work, as far as the change reaches them:
  `sh 1-bootstrap/scripts/check.sh` · fmt, clippy and tests in `2-identity` · `sh 3-intelligence/scripts/check.sh` ·
  `python3 0-knowledge/_meta/build.py --check`, `sh 6-transport/sidecars/lxmf-sidecar/run-tests.sh` and `pnpm gen:types` without a diff ·
  `python3 -I -B verify/run.py --tier fast --ci --scratch <dir>`. All of them before a merge to `main`, whose result is written in the handoff.
- **Start of every session, before reading the plan or touching a file:** `git fetch origin && git pull --ff-only` in `os/`
  and in `../website/`, and work only on that base. If local commits exist and `origin/main` has moved, `git pull --rebase`,
  re-run the gates, then continue. `hooks/pre-commit` refuses a commit on a `main` that is behind `origin/main` (it fetches
  first; offline it warns and lets the commit through); activate it once per clone with `git config core.hooksPath hooks`.
  Push when the work is verified and committed.
- **Raspberry Pi is the floor (owner rule, 2026-10-19):** the OS without the local models was confirmed to run on a Raspberry Pi, and the
  required configuration stays that way: super light and super efficient. The base install is the thin 111 layer only; everything third-party is
  a separate, on-demand component that weighs nothing (no process, listener, loaded code, timer or open file) while it is off. No task may add a
  resident process, a periodic poll, a runtime dependency or a build-time weight to the required configuration without the owner's say; measure
  (RSS, binary size, listeners) and record it in the layer's `TASKS.md` when it changes.
- Ask the owner on interpretive forks; do not assume. Never reinvent the wheel: adopt existing projects, host their
  panels, do not recreate them.
- **Linux hygiene while building and testing:** nothing of ours stays running that the next step does not need. Dev servers
  (`pnpm dev`, Vite preview), `111 daemon`, headless Chrome, stub sidecars and relays are started for a check and stopped
  when it ends; the harnesses tear down their own namespaces. Before handing work to a subagent and after it returns,
  nothing of ours is listening or running (`ps` / `ss` check); a subagent starts a server only for its own check and stops
  it. Kept scratch roots (`SMOKE_KEEP=1` → `/tmp/111-smoke.*`) are deleted once inspected; temporary files and private
  `CARGO_TARGET_DIR`s live under the session scratchpad, never in the repo. At most two cargo builds at once on the 12 GB
  box; `smoke.sh` and `panel-lint.sh` never together.
