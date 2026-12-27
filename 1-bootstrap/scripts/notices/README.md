# scripts/notices: inputs for the Layer 5 paths of `gen-notices.py`

Data files, no code. They describe what Cargo and pnpm cannot list: components **built or installed outside the Rust
workspace**, and the copyright lines of dashboard packages that publish no license file. `python3 -I scripts/gen-notices.py` reads them; `--check` hashes them and fails when one changed;
a missing row fails the generator itself.

| File | What | When it changes |
|---|---|---|
| `meshmud-<tag>.go.mod`, `meshmud-<tag>.go.sum` | byte-for-byte copies of the pinned upstream tag's `go.mod` / `go.sum` (data, not source). `meshmud-build.sh` compares them with the tarball it builds | when `MESHMUD_TAG` moves |
| `go-licenses.txt` | `module \| version \| SPDX \| copyright \| repository` for every `require` of that go.mod, the main module and `std`. Read each module's `LICENSE` at that version (Go module proxy zip) | with the snapshot; CI fails a binary that links a module not listed |
| `python-licenses.txt` | `name \| version \| SPDX \| copyright \| repository` for every package in `5-messaging/sidecars/meshtastic-presence/meshtastic-presence-lock.txt` | with the lock |
| `js-licenses.txt` | `name \| version \| SPDX \| copyright \| source \| also` for every dashboard package whose files carry no copyright line under a license asking for one; `source` is the upstream file at the published commit, `also` a further notice it attaches, or `-` | with `4-interface/ui/pnpm-lock.yaml` |
| `tests/` | `build-scripts-gate.sh` (verify paths of the two build scripts against synthetic tarballs), `test_layer5_notices.py` (the generator's Go / Python / JS / pin checks on a temp copy) | |

Pins live in the build scripts, one `NAME="value"` line each (`MESHMUD_*` in `meshmud-build.sh`, `WEB_*` in
`meshtastic-web-build.sh`); the generator hashes those lines, not the whole script.

Moving a pin: fetch the new tarball, update the pin lines, replace the snapshots, update `go-licenses.txt`, run
`meshmud-build.sh --verify-only`, run `gen-notices.py`, review the diff.

Run the tests (from `os/1-bootstrap`):

```sh
sh scripts/notices/tests/build-scripts-gate.sh
python3 -I -B -m unittest discover -s scripts/notices/tests
```
