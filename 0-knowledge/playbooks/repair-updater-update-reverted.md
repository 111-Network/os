---
title: Understand a reverted update
category: playbook
status: candidate
summary: An update failed its health check and was reverted.
tags: [offline, runtime]
last_verified: 2026-12-24
---
An update failed its health check and was reverted.

## What it is

A new release runs on probation. When it is not healthy for long enough, Layer 1 goes back to the previous one. That
has already happened.

## Use when

The Repairs page shows an incident for `updater` with the reason `update_reverted` (layer 1).

## Do NOT use when

The update confirmed its health: no incident opens.

## Details

### Symptom

The update record shows a release that never confirmed its health, and an older one is running.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 1
subject = "updater"
reason = "update_reverted"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "probation_fail"
when = ["open"]
[cause.action]
action = "human_step"
steps = [
  "Nothing to undo: Layer 1's probation reverted to the previous release",
  "Wait for a newer release. The monotonic floor refuses anything older than it has recorded",
  "Do not edit `state/floor.json` or `state/update.json`, and do not move the `current` link by hand",
]
```

### Causes

- `probation_fail`: the new release did not stay healthy through its probation.

### Verify

The node runs the previous release and stays healthy.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

An `update.rollback` action: rejected for v1, the probation already does it.

## Links

- 9-evolution/README.md §3.4, §6.3
