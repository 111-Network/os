---
title: Keep Android from killing the daemon
category: playbook
status: candidate
summary: Android ended the daemon process; re-provision the phone's settings.
tags: [offline, runtime]
last_verified: 2026-12-24
---
Android ended the daemon process; re-provision the phone's settings.

## What it is

Android may kill background processes. The phone setup turns that behaviour off, and an update or power-down can
turn it on again.

## Use when

The Repairs page shows an incident for `111d` with the reason `killed_by_os` (layer 1).

## Do NOT use when

The node is a Linux machine, where this reason is not reported.

## Details

### Symptom

The daemon's previous run ended with a kill signal on a phone.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 1
subject = "111d"
reason = "killed_by_os"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "os_kill"
when = ["open"]
[cause.action]
action = "human_step"
steps = [
  "On your computer, connected to this phone, run `111 install --phone` again",
]
```

### Causes

- `os_kill`: Android ended the process, often its limit on background processes.

### Verify

No further kill is recorded after the phone is set up again. The incident closes after a quiet minute.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

Restarting the daemon: rejected, it already restarted and would be killed again.

## Links

- 9-evolution/README.md §3.4, §6.3
