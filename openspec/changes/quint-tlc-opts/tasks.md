## 1. tlc_opts for Quint

- [x] Add `tlc_opts` to `QuintJob`, validated like the TLA kind's; list it in the content id.
- [x] Pass it as the checker options in `expand_quint`.
- [x] Tests: `a_job_file_can_set_tlc_opts_for_a_quint_job`, `tlc_opts_is_part_of_the_content_id`, `a_quint_job_without_tlc_opts_reports_the_deadlock`, `tlc_opts_deadlock_passes_the_flag_to_the_checker`, `an_invariant_violation_still_fails_with_tlc_opts_deadlock`.
- [x] Document it in the operator guides.
