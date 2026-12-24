---
title: Repair an unopenable repair store
category: playbook
status: candidate
summary: The store for repair records cannot be opened.
tags: [offline, storage]
last_verified: 2026-12-24
---
The store for repair records cannot be opened.

## What it is

While it is closed, 111 cannot keep repair records or apply repairs. Your messages are kept elsewhere.

## Use when

The Repairs page shows an incident for `heal` with the reason `store_unavailable` (layer 9).

## Do NOT use when

The message store failed: that is `store_failed`.

## Details

### Symptom

Storage reports the node state store as unavailable.

### Checks

```toml
schema = 1
severity = "critical"

[match]
layer = 9
subject = "heal"
reason = "store_unavailable"

[[check]]
id = "disk"
test = { p = "disk_free_below", percent = 5 }

[[check]]
id = "space"
test = { p = "not", of = { p = "disk_free_below", percent = 5 } }

[[cause]]
id = "disk_full"
when = ["disk"]
[cause.action]
action = "human_step"
steps = [
  "Free space on the disk that holds 111's data, outside 111's own folders",
  "On Linux: run `sudo systemctl restart 111node` (safe to repeat)",
  "On a phone: in Termux run `SVDIR=$PREFIX/var/service sv restart 111node` (safe to repeat)",
]

[[cause]]
id = "open_failed"
when = ["space"]
[cause.action]
action = "human_step"
steps = [
  "On Linux: run `sudo systemctl restart 111node` (safe to repeat)",
  "On a phone: in Termux run `SVDIR=$PREFIX/var/service sv restart 111node` (safe to repeat)",
  "If it stays unavailable, stop: keep every file under `state/`, delete nothing, and report the error",
]
```

### Causes

- `disk_full`: the disk is nearly full.
- `open_failed`: a passing error, wrong file permissions or a damaged file.

### Verify

The store reports as available.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

Deleting the store: rejected, it loses the record of what was changed.

## Links

- 9-evolution/README.md §3.4, §6.3
