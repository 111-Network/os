---
title: Understand an unclean daemon exit
category: playbook
status: candidate
summary: The daemon ended without a clean stop and was restarted.
tags: [offline, runtime]
last_verified: 2026-12-24
---
The daemon ended without a clean stop and was restarted.

## What it is

An exit the daemon did not choose, recorded by the witness or the run marker. The service manager has already
started it again.

## Use when

The Repairs page shows an incident for `111d` with the reason `unclean_exit` (layer 1).

## Do NOT use when

You stopped or restarted the service yourself and the stop completed: that records nothing.

## Details

### Symptom

The daemon's previous run ended without a clean stop.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 1
subject = "111d"
reason = "unclean_exit"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "crashed"
when = ["open"]
action = { action = "advise", text = "The daemon ended unexpectedly and was restarted. On Linux, `journalctl --namespace=111node -u 111node` shows what the daemon printed before it ended. If it repeats, report that output." }
```

### Causes

- `crashed`: the process crashed or was ended from outside.

### Verify

No further unclean exit is recorded.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Restarting the daemon: rejected, the service manager already did.

## Links

- 9-evolution/README.md §3.4, §6.3
