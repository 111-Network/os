# verify/: run the checks, read a failure

`run.py` runs the repo's own gates and harnesses and writes one record per result. It replaces none of them. It is stdlib
Python (3.11 or newer), and nothing under `verify/` ships to a node. `DIR` below is a scratch directory outside the tree.

## Three commands

```
python3 -I -B verify/run.py --changed                        # 1. what my edit touches, and the command that runs it
python3 -I -B verify/run.py --scratch DIR --tier fast        # 2. run (default tiers: fast,slow; ns is opt-in)
python3 -I -B verify/run.py --explain L3-L4:chat-relay       # 3. orient on a seam or a check before editing
```

Tiers: `fast` takes seconds and builds nothing; `slow` runs cargo and pnpm builds and suites; `ns` needs namespaces
or root, takes minutes and runs one at a time. Narrow with `--seam ID`, `--check ID` or `--layer N`. `--list` prints
the plan and runs nothing. Beside other agents on one box, add `--shared-box`.

## A red run: what to do next

1. Read the last line. `VERIFY GREEN` exits 0, `VERIFY RED (n FAIL)` exits 1, a usage error exits 2.
   `VERIFY GREEN (n SKIPPED — not a full run)` also exits 0: read the SKIPPED lines before you trust it.
2. Start with a FAIL block that has no `after:` line. `after:` means an earlier failure of the same harness came first.
3. Open the log at the line the block names (`log: …/out.log:N`).
4. Read the files after `read first:` and the spec sections beside them. For more on the seam, run `--explain <seam>`;
   if the seam is `-`, run `--explain <check>` with the record's `check`.
5. Run the `rerun:` command. It is the narrowest reproduction there is: one test for cargo, vitest and pytest, the
   whole harness for `ns` (its cost is in `rerun_cost`). `--check <check>` runs the same check under the runner's rules.
6. After the fix, run `--changed` and then the command it prints.

## The summary

`DIR/<run-id>/summary.txt`, also printed on stdout.

```
verify: 1214 PASS, 2 FAIL, 9 SKIPPED — 14 checks, fast+slow, 6m12s — DIR/<run-id>/results.jsonl
note: 28 fake(s) checked against nothing they mirror (parity = "none")
FAIL L3-L4:chat-relay [L3↔L4] l1.node111.api_v1_relay/<test>: <reason>: <error line>
     after: <id of the earlier failure>
     read first: <files> (a, under test; b is a fake) · spec 4-interface/README.md §10
     rerun: cargo test … -- --exact <test> · log: DIR/<run-id>/l1.gate/out.log:5121
     kept by the harness: <dir>
SKIPPED L2-L7:epoch-linkkey l7.g11: <why>
VERIFY RED (2 FAIL)
```

| Part | Meaning |
|---|---|
| counts line | records (not checks) by status, then checks run, tiers, wall time, the records file |
| `note:` | a standing reminder or a fact about the run (dead-run leftovers killed, a log cut); not a failure |
| `L3-L4:chat-relay` | the first seam of the record; `-` when the check is tied to none |
| `[L3↔L4]` | the layers involved (`X` is cross-cutting) |
| record id | `<check>`, or `<check>/<test or phase/assertion>` |
| reason, error line | why the runner calls it a failure, and the last line of the assertion that looks like an error |
| `after:` | read that failure first (only on a cascade) |
| `read first:` | the side of the seam to read: against a fake it is the side under test, else the producer of the data |
| `rerun:` / `log:` | the command to paste and the evidence, as `file:line` |
| `kept by the harness:` | a scratch directory the harness itself kept (`daemon.log` and the like) |

A green check's scratch is deleted; a red one's is kept under `DIR/<run-id>/<check>/` (`--keep` keeps all).

## results.jsonl

One JSON object per line. The first is `"kind": "run"`: head, dirty tree, euid, tools found, namespaces usable, the
flags and the checks planned, so that every skip reason can be checked. Then one `"kind": "check"` record per result:

| Field | Meaning |
|---|---|
| `v` | record format version |
| `id`, `check` | the result, and the catalog entry (`checks.toml`) it belongs to |
| `seams`, `layers` | where it sits in the seam map (`seams.toml`) |
| `status` | `PASS`, `FAIL` or `SKIPPED`, nothing else |
| `reason` | always set for SKIPPED; for FAIL a short cause (`exit 1`, a timeout) when there is one |
| `assertion` | the failing lines verbatim, at most 2 KB |
| `log`, `log_line` | the check's `out.log` and where the evidence starts |
| `rerun`, `rerun_cost` | the command that reproduces it, and roughly what it costs |
| `spec`, `sides` | the spec sections and the files on sides `a` and `b` |
| `read_first` | `a` or `b` |
| `fake` | the fake in use (`path`, and `mirrors`: the side it stands for), or null |
| `strength` | how real the proof is: `R` running system, `I` integration, `F` against a fake, `C` compiled or static, `N` none |
| `tier`, `duration_s` | cost class and time |
| `phase` | the harness phase, when known |
| `after`, `kept` | as in the summary |

## Failures that are not an assertion

| You see | It means | Do |
|---|---|---|
| `hygiene/<check>` | a process or listener was left running | stop it in the check's cleanup; the record names pid and command |
| `hygiene/<check>/tree` | the check changed the working tree | send its output to scratch |
| `harness did not finish (last phase: …)` | the harness died before its closing line | read `out.log` from that phase |
| `timeout after …` | the check outran its limit and was killed | read the end of `out.log` |
| `exit N but no failing result was parsed` | it failed in words the adapter does not know | read `out.log` |
| `lock … not free after …` | another run holds it | wait for that run, or `--lock-wait S` |
| `runner` | the run was interrupted or the runner itself broke | run again; the text says which |
| SKIPPED `needs x (missing)` | a tool is absent | install it, or leave it to a box that has it |
| SKIPPED `not reached (…)` | the gate stopped earlier | fix that failure, run again |
| SKIPPED `not attributed (shared box)` | it cannot be proven this run's doing | run again on a quiet box |
| SKIPPED `known: …` | a listed known failure (`[[known]]` in `checks.toml`), for example as root | nothing; a non-root run tests it |

`--require` turns every SKIPPED into FAIL, for a lock run.

## In CI

The `cross-layer` job of `.github/workflows/ci.yml` runs the `fast` tier and uploads the artifact `cross-layer-results`:
`results.jsonl`, `summary.txt` and the `out.log` of each check that failed (a green check's scratch is deleted, its log
with it). Download it and read it as above; paths inside are the runner's, so match a log by its `<check>/out.log` tail.
A check SKIPPED for a missing tool fails the job; other SKIPPED records show as warnings.

## Changing the map

A new test file, harness or seam is registered in `checks.toml` or `seams.toml`; `run.py --lint` says what is
missing. `--matrix` prints the seam by evidence tables. The runner's own tests:
`python3 -I -B -m unittest discover -s verify/tests -t .`. Design: `plan/cross-layer/test-system/options.md`.
The lab (real installs on several machines) is separate: `lab/README.md`.
