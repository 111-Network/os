# The lab

Real 111 nodes on an isolated network: Debian 12, Fedora and Arch machines under a real systemd, 111 installed on each by the one
command, then used as a mesh while machines, links and power misbehave. Design and rules: `plan/cross-layer/lab/design.md`.
A gate proves one layer's contract; the lab proves that the OS as a whole keeps the root README's promises.

## Run it

Needs root, docker (`docker` and `dockerd`), `unshare`, `nsenter`, `ip`, `ss`, `tc`, `nft`, `iptables`, `minisign`, python 3.13,
about 10 GB of disk and 6 GB of memory.

```sh
python3 -I -B verify/lab/lab.py images                       # the one online step: machines, site mirror, companions
python3 -I -B verify/lab/lab.py release --bin 111 --agent 111-agent   # static x86_64 builds; signs N, a good N+1, a broken N+2
python3 -I -B verify/lab/lab.py run                          # the isolation check, then every scenario; `run s2 --keep` for one
                                                             # as many at once as fit the free memory (--jobs)
python3 -I -B verify/lab/lab.py up                           # hub, a1 and a2 with 111 installed, to look around in
python3 -I -B verify/lab/lab.py exec a1 111 fabric status    # a command (or a shell) there; also: status, down, list
```

What outlives a run (releases, mirror, the lab's copy of its images) is in `$LAB111_HOME`, else `~/.cache/111lab`; nothing is
written into the tree. A red run leaves every machine's journals in `evidence` there, in a folder it names; `down --all` removes
them. Through the repo's runner: `python3 -I -B verify/run.py --check x.lab.s1-install --scratch DIR`.

## What it holds to

- Root of a machine is nobody on the box. systemd needs `CAP_SYS_ADMIN`, and a root that has it and shares the box's users owns
  the box; so the machines run in a docker daemon of the lab's own (`lab111/daemon.py`), with user namespaces. The box's docker
  only builds the images (`images`), which are copied over when they are new.
- No way out: that daemon is in a network namespace without an uplink; in there every network is docker `--internal`, nothing is
  published, no proxy variable goes in.
- `run` and `up` first try all of it from inside a machine, and stop when something gives: connections to the internet and to the
  box, the kernel's settings through a proc of its own, the limits as the kernel holds them.
- Every container is audited before it starts (`lab111/world.py`, `audit`): limits, the fifteen capabilities systemd needs,
  docker's own seccomp profile, no privilege, no device, no socket, no writable host path but its own cgroup directory.
- Everything carries the label `111lab=<run>`, and `down` goes by it. When the last command that uses the lab's docker is over,
  however it ended (`kill -9` too), a guardian removes the worlds nobody kept and stops the daemon, and its bridges, firewall
  lines and tables go with it. A signal takes the world down first and collects nothing.
- Releases are signed with the repo's DEV-ONLY fixture key, and only while that is the tree's trust anchor.

## What a run proves

That the documented line installs a working node on three distros; what it leaves open, running and on the disk; that nodes find
each other, and that messages survive a recipient without power, a partition and a hub without power: through the API, the CLI,
the wire and the disk, never through an internal. A FAIL is the product's until shown otherwise; it is reported, not worked around.

## What it cannot show

- Three things differ from a person's install. The channel is `http://install.111.network`, since a node trusts only public
  certificates: the shim gets `SHIM111_BASE_URL`, and the installer `NODE111_MANIFEST_BASE` through a loopback forward, as it
  refuses `http://` to another machine. Packages and wheels come from a site mirror. And `systemd-detect-virt` answers `none`, or
  the installer would take its reduced path for containers (`machine(…, plays="container")` tells it the truth).
- Direct peers (no hub) need `fabric/settings` edited on both nodes: the product has no API or command for it.
- An installed node looks for updates only at the two public addresses, which do not answer here; updates go through
  `111 update --from` or a hub.
- The distro packages are signed by their distro and fetched at image build, but not pinned; the bases and companions are.
- On a box with cgroup v2 alone the lab writes the limits itself; that path is not tested yet (this lab ran on a hybrid one). The
  self-check reads the limits back from the kernel there as here.
- Radio, USB, phones, ARM, SD-card wear, a kernel crash (the page cache survives a power cut here), IPv6 where the box has none,
  delay and reorder (no netem in this kernel). Those stay with the hardware runbooks.

## Add a scenario

`scenarios/s<n>_<name>.py` with `TITLE`, `IMAGES`, `MEMORY` (GB, its machines' limits together) and `run(world, c)`; `lab.py run
s<n>` finds it. Then a `[[check]]` in `verify/checks.toml`.

```python
def run(w, c):                                     # w: World, c: Checks
    lan, wan = w.lan("lan-a"), w.wan()             # networks; .router is the default route (nobody forwards)
    channel = w.channel([lan, wan])                # install.111.network; channel.publish("2026.12.25") moves "stable"
    a = Node(w.machine("a1", "fedora", [lan], memory="1g", cpus=1))     # booted; a.m is the Machine; 512m and 2 CPUs else
    c.need(not install_all([a]), "111 is installed")                    # the one command; need() ends the scenario
    got = a.api("PATCH", "/fabric/settings", {"hub_role": True})        # Response: .status .json .headers .text
    a.cli("fabric", "offer", sudo=False); a.get("/status"); a.id(); a.card(); a.add(card=…); a.contact(peer)
    ids = [a.send(peer, "text")]; a.heard(peer); a.states(peer, ids)
    c.until(lambda: a.all_in(peer, ids, "delivered"), "it arrives", 60)  # polls (yes?, seen); a FAIL says what it saw last
    c.until(shows(a.hub, "reachable"), "its hub answers", 30)            # the same for one field of an answer
    ev = a.events(); ev.all("message"); ev.stop()  # the SSE stream
    call(a.m, "GET", "http://10.111.1.11:11180/")  # from one machine to another
    a.m.power_cut(); a.m.power_on(); a.m.shut_down(); a.m.boot_id()
    a.m.sh("…", user="lab"); a.m.read(path); a.m.write(path, data, "0600", "node111:node111")
    a.m.journal("-n", "50"); a.m.listeners(); a.m.processes()
    w.links.partition([a.m], [b.m]); w.links.loss(a.m, b.m, 20); w.links.heal()
    w.links.rate(a.m, lan, 256); w.links.cut(a.m, lan); w.links.plug(a.m, lan)
    w.companion("ntfy", image, [wan], ["serve"])   # a server without systemd, read-only, no capability
    c.phase("…"); c.that(x, "…", evidence); c.equal(got, want, "…"); c.stays(probe, "…", 5)
    c.control(caught, "…")                         # a positive control: a check that must see trouble is shown some
    c.beside({"a": lambda c: …, "b": lambda c: …}) # stories that need nothing of each other, at the same time
    c.skip("…", "not built: Layer 9 row D10")      # never a pass
```
