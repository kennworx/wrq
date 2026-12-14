## 1. The kind and its mapping (#350, step 1)

- [x] Tests: `pause_tests.rs`, `supervisor_tests.rs`, `lifecycle_tests.rs`, `tla_service_tests.rs`.
- [x] `Pause` and `PauseKind`; the supervisor records which of the pause request and the cap came first; the runner and the coordinator set `interrupted` and `resume_failed`.
- [x] Protocol 5 refuses 3 and 4 (`protocol.rs`); the client-spec delta, `API.md`, `TLA.md`, `DESIGN.md`.
- [x] `GLOSSARY.md`; strict OpenSpec validation.

## 2. The page and the CLI (#350, step 2)

- [x] Tests: `http_views_tests.rs`, `client_tests.rs`, `ui/tests/pauseKinds.test.tsx`.
- [x] The job record's `pause`; the phase column and the outcome text of `status`; `wrq ls --paused` / `--at-cap`.
- [x] The Frozen, At its cap and Paused cards, the badge words, the top bar's count, the resume form filled in for a cap stop (no size for a TLC checkpoint).
- [x] `GLOSSARY.md`, `API.md`, the `client` and `web-queue` deltas.

## 3. Stats and history (#350, step 3)

- [x] Tests: `stats_tests.rs`, `history_query_tests.rs`, `history_tests.rs` (cli), `ui/tests/stats.test.tsx`.
- [x] `outcome_counted` (`at_cap` for a cap stop) in the stats answer, the run-history filter and `wrq tla runs`; the Stats page's "At cap" column, outcome filter and verdict.
- [x] `API.md`, `docs/pve-operator.md`, the `coordinator-api` delta.
