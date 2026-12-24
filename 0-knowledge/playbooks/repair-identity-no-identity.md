---
title: Repair a node whose identity did not load
category: playbook
status: candidate
summary: The node identity did not load, so messaging is off.
tags: [identity, offline]
last_verified: 2026-12-24
---
The node identity did not load, so messaging is off.

## What it is

The identity is never re-made silently. A damaged one is set aside, and only your recovery words bring it back.

## Use when

The Repairs page shows an incident for `identity` with the reason `no_identity` (layer 2).

## Do NOT use when

The node is waiting for a restore floor: that is `restore_pending`, a different playbook.

## Details

### Symptom

Messaging cannot start: this node's identity did not load.

### Checks

```toml
schema = 1
severity = "critical"

[match]
layer = 2
subject = "identity"
reason = "no_identity"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "not_loaded"
when = ["open"]
[cause.action]
action = "human_step"
steps = [
  "Find the recovery words and NodeId you wrote down. Without them, stop here and change nothing",
  "Make sure no other machine still runs this identity",
  "Know first: a restore discards the paired-hub link key; you pair your hubs again afterwards",
  "On Linux: run `sudo -u node111 111 identity restore`; it refuses to overwrite a live identity",
  "On a phone: in Termux run `. $PREFIX/var/lib/111/profile.env && 111 identity restore`; it refuses to overwrite a live identity",
  "If it says the identity exists, stop: do not move or delete the identity folder",
  "On Linux: run `sudo systemctl restart 111node` (safe to repeat)",
  "On a phone: in Termux run `SVDIR=$PREFIX/var/service sv restart 111node` (safe to repeat)",
]
```

### Causes

- `not_loaded`: the identity files are missing or damaged.

### Verify

The NodeId on the card matches the one you recorded, and messaging starts.

### Undo

A restore writes only where no live identity is; it never replaces one. It does discard the paired-hub link key, so pair
with your hubs again afterwards; that cannot be undone.

## Evidence

### Alternatives considered

Generating a new identity: rejected, peers would no longer know this node.

## Links

- 9-evolution/README.md §3.4, §6.3
