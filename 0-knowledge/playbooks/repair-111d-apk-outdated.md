---
title: Update an outdated Termux add-on on a phone
category: playbook
status: candidate
summary: A newer Termux add-on is pinned than the phone has.
tags: [offline, runtime]
last_verified: 2026-12-24
---
A newer Termux add-on is pinned than the phone has.

## What it is

A phone's Termux add-ons are installed by the computer that set the phone up, never by the phone itself.

## Use when

The Repairs page shows an incident for `111d` with the reason `apk_outdated` (layer 1).

## Do NOT use when

The node is not a phone, or no add-on record exists yet: neither opens this incident.

## Details

### Symptom

A newer Termux add-on is pinned by the release than the one recorded on this phone.

### Checks

```toml
schema = 1
severity = "warning"

[match]
layer = 1
subject = "111d"
reason = "apk_outdated"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "addon_behind"
when = ["open"]
[cause.action]
action = "human_step"
steps = [
  "On your computer, connected to this phone, run `111 install --phone` again",
]
```

### Causes

- `addon_behind`: a newer Termux add-on is pinned than the phone holds.

### Verify

The incident closes when the recorded add-ons match the release's pins.

### Undo

111 changes nothing here; a person runs the steps. They delete no data and can be repeated.

## Evidence

### Alternatives considered

Installing the add-on from the phone: rejected, nothing installs an add-on automatically.

## Links

- 9-evolution/README.md §3.4, §6.3
