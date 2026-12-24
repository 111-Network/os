# The lab: an isolated, realistic test environment (design, 2026-12-24)

**Why.** The gates that exist run the real `111` in network namespaces with a stubbed `systemctl`, one distro (the box's) and hand-made roots. Nothing in
the repo has yet installed 111 the way a person does, on the distros the Layer 1 runbook names (V8: Debian 12, Arch, Fedora), under a real systemd, and
then used the result as a mesh. The lab does exactly that. It replaces no gate: a gate proves one layer's contract, the lab proves the OS as a whole keeps the
README's promises when machines, links and power misbehave.

**Where.** `verify/lab/` (stdlib Python, one entry point `lab.py`; Dockerfiles under `images/`). Repo only: nothing of it is installed on a node (the Pi floor).

## Isolation (hard rules)

1. Every lab network is a Docker network created `--internal`: no route to the internet, the host's LAN or another project. Nothing is published on a host port.
   `lab.py` checks this from inside a node before the first scenario (a connect to a public address must fail) and refuses to go on otherwise.
2. The lab touches only what it labelled: containers, networks, volumes and images carry `111lab=<run>`; `down` removes by label, never by a name pattern.
3. Keys, words and identities are generated in the run and die with it. Releases are signed with the repo's DEV-ONLY fixture key; the lab refuses to sign
   anything when `keys/manifest-pub.key` is not that key (a production key never meets the lab).
4. Every container has a memory, pid and CPU limit and the smallest capability set systemd boots with; no `--privileged`, no host path mounted writable except
   the node's own cgroup directory, no Docker socket inside a container.
5. Images and companion servers are fetched by `lab.py images`, the one step that uses the network, pinned by digest in `images/pins.toml`. A run is offline.
6. No secret of the box or its user is read: the build step gets no environment beyond proxy variables, and those never reach a run container.

## The world

| Machine | Image | Networks | Plays |
|---|---|---|---|
| `channel` | python on alpine | wan, and any LAN a scenario names | `install.111.network`: the shim, the signed channel, the payloads, `/204` |
| `ntfy` | the real ntfy server | wan | the carrier's mailbox |
| `hub-a` | Debian 12 + systemd | lan-a, wan | home hub and gateway of LAN A |
| `a1`, `a2` | Fedora, Arch + systemd | lan-a | members |
| `hub-b`, `b1` | Debian 12, Fedora | lan-b (`hub-b` also wan) | the far island |
| `brain` | the llama.cpp server image + systemd | lan-a | compute hub: the real `llama-server` with a 135M model |
| `radio` | meshtasticd's simulator | lan-a | a real Meshtastic node on TCP |
| `pi` | Debian 12, 1 CPU, 512 MB | lan-a | the Raspberry Pi floor |
| `mallory` | python on alpine | lan-a | an unpaired, hostile device on the LAN |

Links misbehave through what this kernel has: nftables (`numgen random` loss, drops, partitions), `tc tbf` (a slow link), interface down, and a userspace wire for
delay and reorder where a scenario needs it. Machines misbehave through `docker kill` (power loss: every process gone at once, the disk kept), a fresh
`boot_id` per boot (a file mounted over `/proc/sys/kernel/random/boot_id`, else every reboot looks like a daemon restart), a full disk (a small tmpfs or loop
file under `/var/lib/111`), a clock that jumps, and signals to one process.

## Scenarios (each builds its own world, prints `ok:` / `FAIL:` lines and ends `LAB <ID> GREEN | RED`)

| Id | Promise tested | Story |
|---|---|---|
| S1 install | README "one command" · L1 V8 | the documented `curl … \| sh` on Debian, Fedora, Arch; unit active, `/health` ok, identity 0600, only the documented listeners; run again: nothing changes; `111-uninstall` leaves nothing |
| S2 mesh | "reliable delivery first" | a hub and two members enrol; direct and hub-custody messages; the recipient off, then on; delivered once, in order, acknowledged |
| S3 island | "gateways flush pending queues whenever connectivity appears" | LAN A and LAN B joined only through ntfy on an intermittent WAN; messages both ways through outages; no plaintext on the WAN |
| S4 power | "nothing gets lost" | power cuts in the middle of a message storm and of store writes, twenty times; every acknowledged message survives, none twice |
| S5 update | "self-healing" | a good release N+1 is taken; a broken N+2 is reverted by itself; the node says so |
| S6 mallory | "end-to-end encryption", safe by default | the LAN attacker: every write route without a session, the agent's bearer on a write, Host and Origin tricks, path escapes, oversize and slow bodies, floods, replayed fabric frames, a forged release, sniffing: what leaks, what breaks, what stays up |
| S7 floor | the Raspberry Pi floor | 1 CPU, 512 MB: RSS, listeners, processes, open files, wakeups, bytes written per idle hour, idle egress = 0 |
| S8 disk | capacity, never policy | a full disk: honest `store_full`, no corruption, recovery when space returns |
| S9 brain | local AI as the interface | a chat and a task through the real model; the model killed; the hub gone: an honest answer each time |
| S10 radio | "bridges" | the Meshtastic service against a real node |
| S11 heal | Layer 9 | what breaks becomes one incident with a plain cause, and nothing changes without a human |
| S12 store | Layer 8 | history, proposals and decisions survive restarts, updates and an export and import on a new machine |

A scenario tests behaviour a person or another node can see (the API, the wire, the disk after a crash), never an internal. What is not built yet is `SKIPPED (not
built: Layer 9 row D10)`, never a pass.

## What the lab cannot show (stated, so a green run is not over-read)

Radio physics (LoRa, BLE, Wi-Fi roaming), USB hot-plug on real boards, a phone's battery killer, ARM timing, SD-card wear, a real kernel crash (page cache survives
`docker kill`; torn writes are not produced). Those stay with the hardware runbooks.
