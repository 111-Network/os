---
title: Repair a missing identity counter floor
category: playbook
status: candidate
summary: The identity counter file is missing, so nothing is sealed.
tags: [identity, offline]
last_verified: 2026-12-24
---
The identity counter file is missing, so nothing is sealed.

## What it is

A counter file beside the identity stops old messages from being reused. Without it the node sends and receives
nothing.

## Use when

The Repairs page shows an incident for `identity` with the reason `restore_pending` (layer 2).

## Do NOT use when

The identity did not load at all: that is `no_identity`.

## Details

### Symptom

The messaging row says the identity restore floor is missing.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 2
subject = "identity"
reason = "restore_pending"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "counters_gone"
when = ["open"]
action = { action = "advise", text = "If identity/counters was only moved aside, put that same file back, never an older copy, and restart 111. If it is lost, restart 111: it sets this identity aside, keeps it, and asks for `111 identity restore` with your recovery words. Without the words, stop." }
```

### Causes

- `counters_gone`: the counter file was lost, for example by a partial restore or a file cleanup.

### Verify

The messaging row leaves `error` after a restart.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Restoring over the identity: rejected, a live identity is never overwritten; at a restart 111 sets it aside first.
Restoring an older counter file: rejected, it would repeat counters this node has already used.

## Links

- 9-evolution/README.md §3.4, §6.3
