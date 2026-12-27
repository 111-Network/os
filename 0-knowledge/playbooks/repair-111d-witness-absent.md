---
title: Add the missing exit witness
category: playbook
status: candidate
summary: The service lacks the hook that records how the daemon ends.
tags: [offline, runtime]
last_verified: 2026-12-24
---
The service lacks the hook that records how the daemon ends.

## What it is

The witness is one line in the service's own setup. Only the installer writes it; an update does not.

## Use when

The Repairs page shows an incident for `111d` with the reason `witness_absent` (layer 1).

## Do NOT use when

The service setup already holds the witness: the incident closes by itself on the next start.

## Details

### Symptom

The daemon found no exit witness, so it cannot tell how earlier runs ended.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 1
subject = "111d"
reason = "witness_absent"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "no_witness"
when = ["open"]
[cause.action]
action = "human_step"
steps = [
  "On Linux: re-run `sudo 111 install` to add the exit witness",
  "On a phone: on your computer, connected to this phone, run `111 install --phone` again",
]
```

### Causes

- `no_witness`: this node was installed before the witness existed, or its service file was changed.

### Verify

The incident closes when a start finds the witness.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

Letting the daemon edit its own service file: rejected, only a signed install changes it.

## Links

- 9-evolution/README.md §3.4, §6.3
