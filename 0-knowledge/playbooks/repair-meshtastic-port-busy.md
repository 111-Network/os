---
title: Free the Meshtastic board's port
category: playbook
status: candidate
summary: Another program holds the board's port, so meshmud cannot.
tags: [mesh, lora]
last_verified: 2026-12-24
relations:
  depends_on: ["[[meshtastic]]"]
---
Another program holds the board's port, so meshmud cannot.

## What it is

Only one program can use a serial port. The card names the holder.

## Use when

The Repairs page shows an incident for `meshtastic` with the reason `port_busy` (layer 5).

## Do NOT use when

meshmud itself holds the port: that is not reported as busy.

## Details

### Symptom

The Meshtastic row reads `error`: the board's port is in use.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 5
subject = "meshtastic"
reason = "port_busy"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "other_owner"
when = ["open"]
action = { action = "advise", text = "Close the program the card names (a serial console, flasher or another Meshtastic service). Do not unplug during a flash." }
```

### Causes

- `other_owner`: another program opened the board first.

### Verify

The Meshtastic row leaves `error`.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Restarting meshmud: rejected, the port stays held.

## Links

- 9-evolution/README.md §3.4, §6.3
- [[meshtastic]]
