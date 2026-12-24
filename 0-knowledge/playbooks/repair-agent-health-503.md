---
title: Repair an agent that stays not ready
category: playbook
status: candidate
summary: The agent runs but keeps reporting it is not ready.
tags: [agent, runtime]
last_verified: 2026-12-24
---
The agent runs but keeps reporting it is not ready.

## What it is

The agent answers its health check with 503. A restart loses the work it holds in memory.

## Use when

The Repairs page shows an incident for `agent` with the reason `health_503` (layer 3).

## Do NOT use when

The process exited: that is `child_exit`.

## Details

### Symptom

The agent row reads `error`: running but not ready.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 3
subject = "agent"
reason = "health_503"

[[check]]
id = "now"
test = { p = "service_reason", id = "agent", is = "health_503" }

[[cause]]
id = "stuck"
when = ["now"]
verify = "the row leaves error and no new unrequested exit follows"
action = { action = "service.restart", service_id = "@subject" }
```

### Causes

- `stuck`: the agent is up but stayed not ready past its start-up grace.

### Verify

The row leaves `error` and the process stays up.

### Undo

A restart cannot be undone; it loses only what the process held in memory.

## Evidence

### Alternatives considered

Restarting on every incident: rejected, a restart is proposed only where the checks show it can help.

## Links

- 9-evolution/README.md §3.4, §6.3
