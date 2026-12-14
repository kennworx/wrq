## 1. Store

- [x] Failing tests `a_settled_run_adds_one_entry_with_its_series`,
  `a_resumed_run_is_one_entry_with_its_pause_time`, `a_cache_hit_adds_no_entry`,
  `the_history_survives_a_restart`, `the_migration_upgrades_an_existing_store` and the history
  conformance suite.
- [x] `RunEntry`, `RunKey`, the `Store` methods, the SQLite tables and the migration.
- [x] Hash the package at submission, track the run across resumes, record the entry on settling.

## 2. Spec and glossary

- [x] Add the requirement to the `tla-execution` spec and the terms to the glossary.
- [ ] Run strict OpenSpec validation, clippy, gate and format; self-review; open the Merge Request.
