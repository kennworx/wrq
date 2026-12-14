## 1. Estimate

- [x] Tests in `tla_history_estimate_tests` (scaling by pace, spread and run count, no comparable
  complete run, a run that never reached the level, too few levels, steps and coarse flag, peaks,
  JSON shape), shown failing against a stub, then `estimate_from_history`.

## 2. Spec and glossary

- [x] Add the requirement to the `tla-execution` spec and the term to the glossary.
- [x] Run strict OpenSpec validation, clippy, gate and format; self-review; open the Merge Request.

## 3. The CLI line (step 2)

- [x] Tests for `compare_with_history` and its text (previous run at the level, signed percentage,
  skipped runs, no level, too few levels, spread, coarse), for the coordinator (the five newest
  comparable complete runs, own and changed runs left out, evicted series) and for `wrq status`.
- [x] `Progress.comparison`, filled for a running TLA job; `status` and the `wrq:` line show it in
  place of the single-run estimate.

## 4. The page (step 3)

- [x] Tests for the page: the headline, the selector with the not-comparable marks, the overlay with
  steps, each run at the level, no history, a dropped series (`ui/tests/comparison.test.tsx`), the pure
  helpers (`comparison.test.ts`) and the API (`http_comparison_route_…`, the job's `tla` fields).
- [x] `GET /api/jobs/:id/comparison`, the level rows' size, memory and disk, and the run's key.
- [x] The `Comparison` component in the progress panel's slot.
