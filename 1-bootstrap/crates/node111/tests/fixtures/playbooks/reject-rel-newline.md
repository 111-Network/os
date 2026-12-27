## Details

### Symptom

A case.

### Checks

```toml
schema = 1

[match]
layer = 3
subject = "model"
reason = "child_exit"

[[check]]
id = "degraded"
test = { p = "service_state", id = "model", is = "degraded" }

[[check]]
id = "new"
test = { p = "file_exists", rel = "state/a\n" }

[[cause]]
id = "k"
when = ["degraded", "new"]
action = { action = "advise", text = "Seen." }
```
