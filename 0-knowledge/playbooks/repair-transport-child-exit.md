---
title: Repair the mesh transport's exit
category: playbook
status: candidate
summary: An unrequested exit of rnsd and its repairs.
tags: [mesh, networking]
last_verified: 2026-12-24
relations:
  depends_on: ["[[reticulum]]"]
---
An unrequested exit of rnsd and its repairs.

## What it is

The supervisor restarts a child that exits, and holds it after five exits in a minute. Only that held state is
proposed a restart.

## Use when

The Repairs page shows an incident for `transport` with the reason `child_exit` (layer 6).

## Do NOT use when

You stopped or restarted it yourself: a requested exit opens no incident.

## Details

### Symptom

An unrequested exit of this process; the card shows its exit code or signal.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 6
subject = "transport"
reason = "child_exit"

[[check]]
id = "degraded"
test = { p = "service_state", id = "transport", is = "degraded" }

[[check]]
id = "restarting"
test = { p = "not", of = { p = "service_state", id = "transport", is = "degraded" } }

[[cause]]
id = "held_degraded"
when = ["degraded"]
verify = "the row leaves error and no new unrequested exit follows"
action = { action = "service.restart", service_id = "@subject" }

[[cause]]
id = "single_exit"
when = ["restarting"]
action = { action = "advise", text = "rnsd exited and is being restarted. If it repeats, read its log and check the radio and network interfaces." }
```

### Causes

- `held_degraded`: the supervisor held rnsd after repeated exits.
- `single_exit`: an exit the supervisor is already recovering from.

### Verify

The process stays up and the row leaves `error`.

### Undo

A restart cannot be undone; it loses only what the process held in memory.

## Evidence

### Alternatives considered

Restarting on every incident: rejected, a restart is proposed only where the checks show it can help.

## Links

- 9-evolution/README.md §3.4, §6.3
- [[reticulum]]
