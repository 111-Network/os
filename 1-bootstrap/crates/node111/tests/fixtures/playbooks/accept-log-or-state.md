## Details

### Symptom

A case: two checks that hold through a state or through log text, for the evaluator's run-time
rule (a cause satisfied by `log_contains` leaves alone files `advise` only).

### Checks

```toml
schema = 1

[match]
layer = 3
subject = "model"
reason = "child_exit"

[[check]]
id = "either"
[check.test]
p = "any"
of = [
  { p = "service_state", id = "model", is = "degraded" },
  { p = "log_contains", id = "model", literal = "failed to allocate" },
]

[[check]]
id = "looping"
[check.test]
p = "any"
of = [
  { p = "restarts_at_least", id = "@subject", n = 5 },
  { p = "log_contains", id = "@subject", literal = "out of memory" },
]

[[cause]]
id = "restart_it"
when = ["either"]
action = { action = "service.restart", service_id = "@subject" }

[[cause]]
id = "ask_human"
when = ["looping"]
action = { action = "human_step", steps = ["Free some memory, then restart the model."] }
```
