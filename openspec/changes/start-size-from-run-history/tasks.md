## 1. Start size from the run history (#57)

- [x] Tests: `host_config_tests.rs` (the size rule: no history, exactly at a cap, over every cap, the factor), `submit_tests.rs` (last complete run, a failed last run, two projects, other job and configuration, declared and submit size), `history_tests.rs` (a resumed run's running time).
- [x] `HostConfig::start_size`; `Coordinator::start_size` reads `Store::runs`.
- [x] `DESIGN.md`, the coordinator README; strict OpenSpec validation.
