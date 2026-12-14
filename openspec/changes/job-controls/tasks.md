## 1. Ledger and pool

- [x] Tests `freeze_frees_the_cpus_but_keeps_the_memory`, `unfreeze_waits_for_free_cpus`,
  `a_held_job_is_skipped_by_admission_until_released` and the pool test, then hold/release,
  freeze/unfreeze/thaw.

## 2. Runner

- [x] Docker tests for freeze, unfreeze, cancel while frozen and the pause request; the supervisor
  test `a_pause_request_stops_the_engine_at_its_next_checkpoint`; then `set_frozen`,
  `request_pause` and the runner verbs.

## 3. Coordinator and HTTP

- [x] Tests `a_container_job_refuses_pause_freeze_and_hold`,
  `the_http_controls_call_the_same_operations_as_the_cli` and the controls tests, then the verbs,
  the service steps and the endpoints.

## 4. Client, spec and glossary

- [x] `wrq tla pause|freeze|unfreeze|hold|release` and the status text; specs and glossary.
- [ ] Run strict OpenSpec validation, clippy, gate and format; self-review; open the Merge Request.
