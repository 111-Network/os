---
title: Understand a watchdog restart
category: playbook
status: candidate
summary: The service manager restarted a daemon that stopped answering.
tags: [offline, runtime]
last_verified: 2026-12-24
---
The service manager restarted a daemon that stopped answering.

## What it is

The daemon reports to the service manager at least every 15 seconds. When it goes silent the manager kills and
restarts it.

## Use when

The Repairs page shows an incident for `111d` with the reason `watchdog_kill` (layer 1).

## Do NOT use when

The node is a phone, which has no service watchdog.

## Details

### Symptom

The previous run was ended by the watchdog.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 1
subject = "111d"
reason = "watchdog_kill"

[[check]]
id = "disk"
test = { p = "disk_free_below", percent = 5 }

[[check]]
id = "space"
test = { p = "not", of = { p = "disk_free_below", percent = 5 } }

[[cause]]
id = "disk_full"
when = ["disk"]
action = { action = "advise", text = "The disk is nearly full and the daemon stopped answering. Free disk space; do not delete files under /var/lib/111." }

[[cause]]
id = "stalled"
when = ["space"]
action = { action = "advise", text = "The daemon stopped answering and was restarted. Check for a slow or failing disk and low memory. On Linux, `journalctl --namespace=111node -u 111node` shows what the daemon printed before it ended." }
```

### Causes

- `disk_full`: the disk is nearly full and writes stalled.
- `stalled`: the machine was overloaded, short of memory or waiting on slow storage.

### Verify

No further watchdog restart is recorded.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Lengthening the watchdog: rejected, it would hide a hung daemon.

## Links

- 9-evolution/README.md §3.4, §6.3
