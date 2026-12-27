---
title: Make room in a full message store
category: playbook
status: candidate
summary: The message store is full; new items cannot be saved.
tags: [messaging, storage]
last_verified: 2026-12-24
---
The message store is full; new items cannot be saved.

## What it is

111 already removes what its rules allow. What remains is never removed by itself.

## Use when

The Repairs page shows an incident for `fabric` with the reason `store_full` (layer 5).

## Do NOT use when

Messages merely wait for a hub that is out of reach: that is normal.

## Details

### Symptom

The messaging row reads `error`: the store is full.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 5
subject = "fabric"
reason = "store_full"

[[check]]
id = "disk"
test = { p = "disk_free_below", percent = 5 }

[[check]]
id = "space"
test = { p = "not", of = { p = "disk_free_below", percent = 5 } }

[[cause]]
id = "disk_full"
when = ["disk"]
action = { action = "advise", text = "The disk is nearly full. Free space outside 111's own folders; never delete the message store." }

[[cause]]
id = "over_limit"
when = ["space"]
action = { action = "advise", text = "Raise a class limit under Settings, Messaging. Do not lower one: that removes items. Never delete the store file." }
```

### Causes

- `disk_full`: the disk itself is nearly full.
- `over_limit`: the kept items reached the store's limit.

### Verify

The messaging row leaves `error` and new messages are saved.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Lowering a quota by action: rejected, it evicts stored items.

## Links

- 9-evolution/README.md §3.4, §6.3
