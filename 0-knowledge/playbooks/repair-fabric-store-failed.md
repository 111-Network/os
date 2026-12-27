---
title: Repair a message store that will not open
category: playbook
status: candidate
summary: The message store could not be opened, so messaging stopped.
tags: [messaging, storage]
last_verified: 2026-12-24
---
The message store could not be opened, so messaging stopped.

## What it is

The store holds messages waiting to be sent or read. No step here removes or rewrites it.

## Use when

The Repairs page shows an incident for `fabric` with the reason `store_failed` (layer 5).

## Do NOT use when

The identity did not load: that is `no_identity`.

## Details

### Symptom

The messaging row reads `error`: the message store could not be opened.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 5
subject = "fabric"
reason = "store_failed"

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
  "If the store still does not open, stop: keep its files, do not delete or repair them, and report the error",
]
```

### Causes

- `disk_full`: the disk is nearly full.
- `open_failed`: a passing error, wrong file permissions or a damaged store file.

### Verify

The messaging row leaves `error`.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

Deleting the store so a new one is made: rejected, it loses messages.

## Links

- 9-evolution/README.md §3.4, §6.3
