## Implementation

- [x] Reproduce with a fake Docker whose `docker stats` never returns and ignores TERM
  (`stuck_stats_tests`).
- [x] Kill each Docker child at its deadline from the runner, and wait for it (`bounded.rs`).
- [x] Sample the usage apart from the polls (`Runner::sample_stats`, started by the service).
- [x] Update the glossary entry **Poll round**.
- [x] Validate the OpenSpec change and run project checks.
