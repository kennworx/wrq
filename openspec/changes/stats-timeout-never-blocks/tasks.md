## Implementation

- [x] Per-container, concurrent, 5 s bounded `docker stats` (`stats.rs`); no sample is no error.
- [x] Maintenance of the combined service on its own thread.
- [x] The client names why a silent call ended.
- [x] Tests: `a_stats_call_that_times_out_is_no_sample_for_that_container_only`,
  `ls_and_status_answer_while_a_stats_call_hangs`, `an_empty_reply_is_an_error_with_a_message`.
- [x] Validate the OpenSpec change and run project checks.
