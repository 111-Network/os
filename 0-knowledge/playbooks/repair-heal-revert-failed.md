---
title: Handle a change that could not be undone
category: playbook
status: candidate
summary: A change failed and could not be put back.
tags: [offline, runtime]
last_verified: 2026-12-24
---
A change failed and could not be put back.

## What it is

A repair that fails its check is put back. Here that failed, or was interrupted, and 111 will not try a second time.

## Use when

The Repairs page shows an incident for `heal` with the reason `revert_failed` (layer 9).

## Do NOT use when

A revert waits for a consent: that is shown as blocked, with its own buttons.

## Details

### Symptom

An attempt is marked `revert_failed` on the Repairs page.

### Checks

```toml
schema = 1
severity = "critical"

[match]
layer = 9
subject = "heal"
reason = "revert_failed"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "half_applied"
when = ["open"]
action = { action = "advise", text = "Stop here. On Repairs, open the attempt, check the setting it names yourself, then choose Leave as is. Delete no files." }
```

### Causes

- `half_applied`: the restore itself failed or the daemon stopped during it.

### Verify

You see the setting at the value you want.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Retrying the restore: rejected, a record is restored at most once.

## Links

- 9-evolution/README.md §3.4, §6.3
