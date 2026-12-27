---
title: Repair a model server whose health check fails
category: playbook
status: candidate
summary: The model server answers its health check with an error.
tags: [llm, runtime]
last_verified: 2026-12-24
relations:
  depends_on: ["[[llama-cpp]]"]
---
The model server answers its health check with an error.

## What it is

The model server answers with an unexpected status. A restart loads the model again.

## Use when

The Repairs page shows an incident for `model` with the reason `health_error` (layer 3).

## Do NOT use when

The process exited: that is `child_exit`.

## Details

### Symptom

The model row reads `error`: the health check answered an error code.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 3
subject = "model"
reason = "health_error"

[[check]]
id = "now"
test = { p = "service_reason", id = "model", is = "health_error" }

[[cause]]
id = "stuck"
when = ["now"]
verify = "the row leaves error and no new unrequested exit follows"
action = { action = "service.restart", service_id = "@subject" }
```

### Causes

- `stuck`: the server's health check answered with an error code.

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
