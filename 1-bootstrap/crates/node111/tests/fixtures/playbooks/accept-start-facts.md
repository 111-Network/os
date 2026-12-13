## Details

### Symptom

A case: the daemon's own facts (§3.3's run marker, the health struct, two roots, the running
release, an installed component), for the evaluator's facts cases.

### Checks

```toml
schema = 1

[match]
layer = 1
subject = "111d"
reason = "unclean_exit"

[[check]]
id = "unclean"
test = { p = "unclean_exit" }

[[check]]
id = "unhealthy"
test = { p = "health_is", of = "daemon", is = "error" }

[[check]]
id = "inbox"
test = { p = "file_exists", root = "state", rel = "heal/inbox" }

[[check]]
id = "pid"
test = { p = "file_exists", root = "run", rel = "111d.pid" }

[[check]]
id = "old"
test = { p = "not", of = { p = "release_at_least", calver = "2026.12.01" } }

[[check]]
id = "kiwix_on"
test = { p = "component_enabled", id = "kiwix", is = true }

[[cause]]
id = "crashed"
when = ["unclean", "inbox"]
action = { action = "advise", text = "The daemon ended without a clean stop; the witness recorded how." }

[[cause]]
id = "sick"
when = ["unhealthy"]
action = { action = "escalate", task = "diagnose" }

[[cause]]
id = "stale"
when = ["old", "pid"]
action = { action = "advise", text = "This release is older than the one that fixed it." }

[[cause]]
id = "heavy"
when = ["kiwix_on", "unclean"]
action = { action = "component.disable", id = "kiwix" }
```
