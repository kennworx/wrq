## 1. Retention

- [x] Failing tests `retention_keeps_the_last_n_runs_per_key`,
  `the_latest_complete_and_the_longest_run_are_always_kept`, `series_are_evicted_before_entries`
  and `history_disk_use_is_bounded_and_reported`.
- [x] The `[history]` host-config table and its defaults.
- [x] The retention rules over the stored runs, applied when a run settles.
- [x] Store methods and the conformance checks for them.

## 2. Showing the disk

- [x] `progress.history` in `wrq status` for TLA and Quint jobs, and `history` in `/api/config`.
- [x] State the default cap in the coordinator README; add the glossary term.
- [ ] Run strict OpenSpec validation, clippy, gate and format; self-review; open the Merge Request.
