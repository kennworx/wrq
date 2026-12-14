## Decisions

- Reuse the sweep's listing and inspection. Subtract only confirmed removals from the observed count and sizes; shared layers can be counted more than once. No engine calls are added to status requests or the sweep.
- Report the start time of the sampled sweep. Before the first inventory there is no report. A failed inventory leaves the previous report unchanged; a sweep stopping early after inventory marks its result incomplete.
- Carry one report per host through the existing runner info and hosts records. The warning is informational and does not change retention or admission. Keep the existing CLI JSON job-list shape.
