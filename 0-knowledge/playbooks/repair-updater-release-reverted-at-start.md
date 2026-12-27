---
title: Understand a release reverted at start
category: playbook
status: candidate
summary: A release that could not start was replaced by the previous one.
tags: [offline, runtime]
last_verified: 2026-12-24
---
A release that could not start was replaced by the previous one.

## What it is

Layer 1 checks an unconfirmed release before each start and goes back to the previous one. That has already
happened.

## Use when

The Repairs page shows an incident for `updater` with the reason `release_reverted_at_start` (layer 1).

## Do NOT use when

You installed a different release yourself on purpose.

## Details

### Symptom

The running release is older than the one that last ran, after a start that never completed.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 1
subject = "updater"
reason = "release_reverted_at_start"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "guard_revert"
when = ["open"]
[cause.action]
action = "human_step"
steps = [
  "Nothing to undo: Layer 1's probation guard put the previous release back before this start",
  "Wait for a newer release. The monotonic floor refuses anything older than it has recorded",
  "Do not edit `state/floor.json` or `state/update.json`, and do not move the `current` link by hand",
]
```

### Causes

- `guard_revert`: the new release failed to start before its probation ended.

### Verify

The node runs the previous release and stays up.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

An `update.rollback` action: rejected for v1, its usable window is about a minute and the guard already acts.

## Links

- 9-evolution/README.md §3.4, §6.3
