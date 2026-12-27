---
title: Repair a model server that does not answer
category: playbook
status: candidate
summary: The model server does not answer its health check.
tags: [llm, runtime]
last_verified: 2026-12-24
relations:
  depends_on: ["[[llama-cpp]]"]
---
The model server does not answer its health check.

## What it is

The model server process is running but its local port does not answer. A restart loads the model again.

## Use when

The Repairs page shows an incident for `model` with the reason `health_unreachable` (layer 3).

## Do NOT use when

The process exited: that is `child_exit`.

## Details

### Symptom

The model row reads `error`: no answer to the health check.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 3
subject = "model"
reason = "health_unreachable"

[[check]]
id = "now"
test = { p = "service_reason", id = "model", is = "health_unreachable" }

[[cause]]
id = "stuck"
when = ["now"]
verify = "the row leaves error and no new unrequested exit follows"
action = { action = "service.restart", service_id = "@subject" }
```

### Causes

- `stuck`: the server process is alive but stopped answering.

### Verify

The row leaves `error` and the process stays up.

### Undo

A restart cannot be undone; it loses only what the process held in memory.

## Evidence

### Alternatives considered

Restarting on every incident: rejected, a restart is proposed only where the checks show it can help.

## Links

- 9-evolution/README.md §3.4, §6.3
- [[llama-cpp]]
