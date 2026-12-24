---
title: Bring the LoRa radio's software back
category: playbook
status: candidate
summary: The software bound to the LoRa radio stopped answering.
tags: [lora, mesh]
last_verified: 2026-12-24
---
The software bound to the LoRa radio stopped answering.

## What it is

The radio is driven by one process: the mesh transport (rnsd), meshmud or meshtasticd.
It has not answered for over a minute.

## Use when

The Repairs page shows an incident for `radio` with the reason `stack_down` (layer 6).

## Do NOT use when

No board is bound: the radio row reads not set.

## Details

### Symptom

The radio row reads `error`: its bound software does not answer.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 6
subject = "radio"
reason = "stack_down"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "stack_silent"
when = ["open"]
action = { action = "advise", text = "The radio row names the process bound to the radio. If that is rnsd or meshmud and it has its own incident, follow that one. Otherwise check the board's cable and power. Do not flash or reset the board." }
```

### Causes

- `stack_silent`: the bound process is held, or runs while the board does not answer, or another program drives it.

### Verify

The radio row reads `live`.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Proposing a restart here: rejected, no check says which process is bound to the radio; the process's own playbook
proposes it.

## Links

- 9-evolution/README.md §3.4, §6.3
