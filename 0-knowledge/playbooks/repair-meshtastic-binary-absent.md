---
title: Install the missing meshmud program
category: playbook
status: candidate
summary: A Meshtastic board is set up but meshmud is missing.
tags: [mesh, lora]
last_verified: 2026-12-24
relations:
  depends_on: ["[[meshtastic]]"]
---
A Meshtastic board is set up but meshmud is missing.

## What it is

meshmud is the process that drives the board. The installer puts it in place.

## Use when

The Repairs page shows an incident for `meshtastic` with the reason `binary_absent` (layer 5).

## Do NOT use when

No board is set up: the row reads not set and opens nothing.

## Details

### Symptom

The Meshtastic row reads `error`: a board is set up, but meshmud is not installed.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 5
subject = "meshtastic"
reason = "binary_absent"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "not_installed"
when = ["open"]
[cause.action]
action = "human_step"
steps = [
  "On Linux: run `sudo 111 install`; it may install a newer release",
  "On a phone: on your computer, connected to this phone, run `111 install --phone` again",
]
```

### Causes

- `not_installed`: the install or upgrade did not place meshmud.

### Verify

The Meshtastic row leaves `error`.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

A typed action: rejected, grammar v1 has none that can do this; a person has to.

## Links

- 9-evolution/README.md §3.4, §6.3
- [[meshtastic]]
