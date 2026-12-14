## 1. Coordinator

- [x] Tests `http_tla_detail_*` in `http_views_tests`, shown failing, then the `tla` block of the
  job detail record.

## 2. UI

- [x] Tests `the_panel_shows_counters_curve_and_eta`, `the_panel_marks_tlc_resolution_as_coarse` and
  `the_panel_handles_no_series_and_a_long_series`, shown failing, then `TlaPanel` on the job page.

## 3. Preview, spec and glossary

- [x] The preview's TLA job runs with levels; `just shots` captures it at a narrow and a wide width.
- [x] Add the requirements to the `web-queue` and `coordinator-api` specs and the term to the glossary.
- [ ] Run strict OpenSpec validation, clippy, gate and format; self-review; open the Merge Request.
