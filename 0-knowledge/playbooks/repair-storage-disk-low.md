---
title: Free space on a nearly full disk
category: playbook
status: candidate
summary: The disk is below the floor 111 keeps free.
tags: [offline, storage]
last_verified: 2026-12-24
---
The disk is below the floor 111 keeps free.

## What it is

Below a small free-space floor 111 pauses large writes and prunes what its rules allow.

## Use when

The Repairs page shows an incident for `storage` with the reason `disk_low` (layer 8).

## Do NOT use when

A store reached its own limit while the disk has room: that is `store_full`.

## Details

### Symptom

Storage reports the disk as low.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 8
subject = "storage"
reason = "disk_low"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "disk_full"
when = ["open"]
action = { action = "advise", text = "Free disk space: remove your own files or add storage. Do not delete files inside 111's data folders by hand." }
```

### Causes

- `disk_full`: other data, or 111's own stores, filled the disk.

### Verify

The low-disk mark clears once space is free.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Deleting stored data by action: rejected, nothing is removed without a person.

## Links

- 9-evolution/README.md §3.4, §6.3
