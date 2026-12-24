---
title: Understand an unclean reboot
category: playbook
status: candidate
summary: The machine restarted without stopping the daemon cleanly.
tags: [offline, runtime]
last_verified: 2026-12-24
---
The machine restarted without stopping the daemon cleanly.

## What it is

The daemon writes a marker while it runs. A different boot with the marker still set means the machine went down
without stopping it.

## Use when

The Repairs page shows an incident for `111d` with the reason `unclean_boot` (layer 1).

## Do NOT use when

You pulled the power on purpose, or rebooted by force: then nothing needs doing.

## Details

### Symptom

The daemon started on a new boot, and its previous run never ended cleanly.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 1
subject = "111d"
reason = "unclean_boot"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "power_or_crash"
when = ["open"]
action = { action = "advise", text = "The machine went down without a clean stop. If you did not cause it, check the power supply and cable. Nothing needs running." }
```

### Causes

- `power_or_crash`: power was lost, the machine froze, or it was reset.

### Verify

No further unclean boot is recorded.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Restarting something automatically: rejected, a restart cannot fix this cause and could hide it.

## Links

- 9-evolution/README.md §3.4, §6.3
