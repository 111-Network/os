---
title: Repair a knowledge base that fails verification
category: playbook
status: candidate
summary: Installed knowledge files do not match the release manifest.
tags: [offline, storage]
last_verified: 2026-12-24
---
Installed knowledge files do not match the release manifest.

## What it is

The installed knowledge files differ from what the signed release lists. The installer checks the installed release
and unpacks it again when a file was altered.

## Use when

The Repairs page shows an incident for `kb` with the reason `verify_failed` (layer 0).

## Do NOT use when

The release carries no knowledge base: that row reads not set and opens no incident.

## Details

### Symptom

The knowledge base row reads `error`: its files do not match this release's manifest.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 0
subject = "kb"
reason = "verify_failed"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "altered"
when = ["open"]
[cause.action]
action = "human_step"
steps = [
  "On Linux: run `sudo 111 install`; it checks the release and unpacks a damaged one again. It may install a newer release",
  "On a phone: on your computer, connected to this phone, run `111 install --phone` again",
  "If it is interrupted, run it again. Do not edit or delete files under `releases/` by hand",
]
```

### Causes

- `altered`: a file in the installed release was changed, cut short or lost.

### Verify

The knowledge base row reads `live` after the daemon restarts.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

Editing the files by hand: rejected, the release is signed and pinned as a whole.

## Links

- 9-evolution/README.md §3.4, §6.3
