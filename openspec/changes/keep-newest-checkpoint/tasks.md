## Implementation

- [x] Tests: `a_job_resumed_twice_keeps_only_its_newest_checkpoint_and_says_its_size`,
  `a_resumed_attempt_with_no_complete_checkpoint_keeps_the_last_complete_one`,
  `a_snapshot_costs_the_bytes_of_its_regular_files_at_any_depth`.
- [x] A settled attempt records `checkpoint_bytes`; the job shows it while it keeps the checkpoint.
- [x] Say so in `docs/pve-operator.md`.
- [x] Validate the OpenSpec change and run project checks.
