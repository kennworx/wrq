## 1. Heartbeat and resolution

- [x] Test `tlx_command_asks_for_progress_with_a_ten_second_heartbeat`; name the interval.

## 2. Coarse TLC

- [x] Test `tlc_levels_are_recorded_once_a_minute_and_flagged_coarse`; add `coarse` to the record.

## 3. Pause and resume

- [x] Docker test `series_continues_across_pause_and_resume`, shown failing against a supervisor
  that drops the baseline or the resume marker, then restored.

## 4. Spec and docs

- [x] Update the `tla-execution` spec, the TLA execution guide and the glossary.
- [ ] Run strict OpenSpec validation, clippy, gate and format; self-review; open the Merge Request.
