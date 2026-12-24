---
title: Understand an optional component's exit
category: playbook
status: candidate
summary: An optional component exited without being asked to.
tags: [offline, runtime]
last_verified: 2026-12-24
---
An optional component exited without being asked to.

## What it is

One playbook serves every optional component; the card names which one.

## Use when

The Repairs page shows an incident for an optional component (its id is the subject) with the reason `child_exit`
(layer 6).

## Do NOT use when

You turned the component off: that records nothing.

## Details

### Symptom

A component's process exited unrequested.

### Checks

```toml
schema = 1
severity = "error"

[match]
layer = 6
subject = "any"
reason = "child_exit"

[[check]]
id = "open"
test = { p = "incident_count_at_least", n = 1 }

[[cause]]
id = "component_exit"
when = ["open"]
action = { action = "advise", text = "The component exited and may be restarted by itself. If it keeps failing, turn it off and on again in Settings and read its log." }
```

### Causes

- `component_exit`: the component crashed or was ended from outside.

### Verify

The component stays up.

### Undo

Advice changes nothing, so there is nothing to undo.

## Evidence

### Alternatives considered

Disabling it by action: rejected, one playbook cannot name the component.

## Links

- 9-evolution/README.md §3.4, §6.3
