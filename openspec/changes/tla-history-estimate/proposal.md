## Why

#88 step 1 of 3: a TLA check's single-run estimate (#58) only extrapolates its own queue. The run
history (#87) holds earlier runs of the same configuration, whose whole curve is known. The CLI line
(step 2) and the page (step 3) need the estimate from them as a pure function with numbers they can
print.

## What Changes

- A pure `estimate_from_history` over a run's level series and the earlier runs of its key gives the
  remaining running time and the peak memory and disk, each as a mean with the distance to the
  farthest run, and the number of runs it rests on.
- It uses only complete runs with the same spec and configuration hashes. Each run is read at the
  level this run has reached: the rest of its running time is scaled by this run's time to that level
  over that run's. A record covering several levels is a step, and marks the estimate coarse.
- With no such run, too few levels or no elapsed time it gives no estimate and says why.

Step 2 adds `Progress.comparison` for a running TLA job: its time at its level against the newest
comparable complete earlier run, and the estimate from up to the five newest such runs, shown by
`wrq status` and the `wrq:` line in place of the single-run estimate.

## Impact

Step 1 is `wrq-runner` only: a new module and its tests, no wire or storage change. The `tla-execution`
spec and the glossary gain the estimate. Step 2 wires it into `wrq status`, `wrq wait` and the `wrq:` line,
replacing the single-run estimate there (an additive, defaulted `comparison` field on `progress`, no
protocol bump; the `client` spec and the glossary gain the comparison); step 3 adds the page: a
`GET /api/jobs/:id/comparison` route, the level rows' size, memory and disk and the run's key in the
job's `tla` panel (additive fields, no protocol change), and the `Comparison` component in the
progress panel's slot.
