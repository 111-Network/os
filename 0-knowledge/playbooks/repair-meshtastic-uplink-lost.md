---
title: Reconnect meshmud to its board
category: playbook
status: candidate
summary: meshmud lost the connection to the board over a minute.
tags: [mesh, lora]
last_verified: 2026-12-24
relations:
  depends_on: ["[[meshtastic]]"]
---
meshmud lost the connection to the board over a minute.

## What it is

meshmud reconnects by itself. When it has not for over a minute, a restart makes it open the port again.

## Use when

The Repairs page shows an incident for `meshtastic` with the reason `uplink_lost` (layer 5).

## Do NOT use when

You unplugged or powered off the board on purpose.

## Details

### Symptom

The Meshtastic row reads `error`: the connection to the board is lost.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 5
subject = "meshtastic"
reason = "uplink_lost"

[[check]]
id = "now"
test = { p = "service_reason", id = "meshtastic", is = "uplink_lost" }

[[cause]]
id = "lost_link"
when = ["now"]
verify = "the row leaves error and no new unrequested exit follows"
action = { action = "service.restart", service_id = "meshtastic" }
```

### Causes

- `lost_link`: the cable, power or board stopped answering. Check them first.

### Verify

The row leaves `error` and nodes are heard again.

### Undo

A restart cannot be undone; it loses only what the process held in memory.

## Evidence

### Alternatives considered

Advice only: rejected, a restart is safe and often reopens the port.

## Links

- 9-evolution/README.md §3.4, §6.3
- [[meshtastic]]
