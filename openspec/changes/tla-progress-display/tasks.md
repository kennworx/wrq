## 1. Render

- [x] Tests `render_*` and `progress_*` in `tla_progress_tests`, shown failing against a stub, then
  `progress_tla` and `TlaProgress::render`.

## 2. Coordinator

- [x] Tests `a_queued_job_shows_its_position_and_what_it_waits_for` and
  `a_running_tla_job_carries_its_counters_and_estimate`, shown failing, then `Progress` on the job
  record, `Coordinator::progress_of` and the waiting line.

## 3. Client

- [x] Tests `status_shows_distinct_states_and_eta`, `json_carries_the_progress_numbers`,
  `status_shows_a_queued_jobs_position_and_what_it_waits_for` and
  `waiting_line_shows_progress_every_minute`, then the status text.

## 4. Spec and glossary

- [x] Add the requirement to the `client` spec and the term to the glossary.
- [ ] Run strict OpenSpec validation, clippy, gate and format; self-review; open the Merge Request.
