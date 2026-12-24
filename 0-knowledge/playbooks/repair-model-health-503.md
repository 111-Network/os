---
title: Repair a model server that stays not ready
category: playbook
status: candidate
summary: The model server keeps reporting that it is not ready.
tags: [llm, runtime]
last_verified: 2026-12-24
relations:
  depends_on: ["[[llama-cpp]]"]
---
The model server keeps reporting that it is not ready.

## What it is

The model server answers 503 while it loads. On a small machine a large model can take longer than the grace period.

## Use when

The Repairs page shows an incident for `model` with the reason `health_503` (layer 3).

## Do NOT use when

The process exited: that is `child_exit`.

## Details

### Symptom

The model row reads `error`: running but not ready.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 3
subject = "model"
reason = "health_503"

[[check]]
id = "now"
test = { p = "service_reason", id = "model", is = "health_503" }

[[cause]]
id = "not_ready"
when = ["now"]
action = { action = "advise", text = "The model may still be loading. Wait a few minutes; a large model is slow on a small machine. If the row stays not ready, restart the model server from the Services page." }
```

### Causes

- `not_ready`: loading a large model is slow, or the loading is stuck. No check can tell them apart: the incident
  count is occurrences since the record first opened, not time waited.

### Verify

The row reads `live`.

### Undo

Advice changes nothing. A restart you make yourself starts the loading again.

## Evidence

### Alternatives considered

Proposing a restart: rejected, it would throw away a slow load; a repeated report does not show that loading is stuck.

## Links

- 9-evolution/README.md §3.4, §6.3
- [[llama-cpp]]
