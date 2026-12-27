---
title: Repair an agent whose health check fails
category: playbook
status: candidate
summary: The agent runs but its health check answers an error.
tags: [agent, runtime]
last_verified: 2026-12-24
---
The agent runs but its health check answers an error.

## What it is

The agent answers its health check with an unexpected status. A restart loses the work it holds in memory.

## Use when

The Repairs page shows an incident for `agent` with the reason `health_error` (layer 3).

## Do NOT use when

The process exited: that is `child_exit`.

## Details

### Symptom

The agent row reads `error`: the health check answered an error code.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 3
subject = "agent"
reason = "health_error"

[[check]]
id = "now"
test = { p = "service_reason", id = "agent", is = "health_error" }

[[cause]]
id = "stuck"
when = ["now"]
verify = "the row leaves error and no new unrequested exit follows"
action = { action = "service.restart", service_id = "@subject" }
```

### Causes

- `stuck`: the agent's health check answered with an error code.

### Verify

The row leaves `error` and the process stays up.

### Undo

A restart cannot be undone; it loses only what the process held in memory.

## Evidence

### Alternatives considered

Restarting on every incident: rejected, a restart is proposed only where the checks show it can help.

## Links

- 9-evolution/README.md §3.4, §6.3
