---
title: Restore the Meshtastic node list
category: playbook
status: candidate
summary: meshmud runs, but the node list reader cannot run.
tags: [mesh, lora]
last_verified: 2026-12-24
relations:
  depends_on: ["[[meshtastic]]"]
---
meshmud runs, but the node list reader cannot run.

## What it is

A small Python reader lists the nodes the board has heard. Its environment is built at install and at daemon start.

## Use when

The Repairs page shows an incident for `meshtastic` with the reason `presence_unavailable` (layer 5).

## Do NOT use when

The node list is merely still loading.

## Details

### Symptom

The Meshtastic row reads `error` with the reason the reader's setup recorded.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 5
subject = "meshtastic"
reason = "presence_unavailable"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "reader_missing"
when = ["open"]
[cause.action]
action = "human_step"
steps = [
  "Read the reason on the Meshtastic card; if Python 3 is missing, install it with your system's package tool",
  "On Linux: run `sudo 111 install` to build the reader again; it may install a newer release",
  "On a phone: on your computer, connected to this phone, run `111 install --phone` again",
]
```

### Causes

- `reader_missing`: the reader's environment could not be built.

### Verify

The node list appears and the row leaves `error`. Messages keep working without it.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

A typed action: rejected, grammar v1 has none that can do this; a person has to.

## Links

- 9-evolution/README.md §3.4, §6.3
- [[meshtastic]]
