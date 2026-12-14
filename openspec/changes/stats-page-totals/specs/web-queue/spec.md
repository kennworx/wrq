## ADDED Requirements
### Requirement: Host totals and sizes on the Stats page
The Stats page SHALL show, above the job overview, the host's totals over the chosen window from `/api/stats`: memory reserved and used (GiB-hours), the share of the reserved memory never used, the share of the time the host was memory-bound, CPUs reserved, used and idle (CPU-hours) and the share of the time it was CPU-bound, with the number of runs counted and the hours and CPUs they span; it SHALL say so when no run in the window has its use metered, and that a run counts whole by the time it ended, so the idle figure is rough over a short window. Below the overview it SHALL show a per-size table (small, medium, big, container) with the full columns, long verdicts and sorting of the model detail tables, in the order the API sends until a column is chosen. The window SHALL choose the totals and both tables; the project, kind and outcome filters SHALL choose the rows of the tables and not the totals.

#### Scenario: Totals over a window
- **WHEN** the user chooses the window "last 24 hours"
- **THEN** the page reads the answer again with `window=24h` and the totals and both tables show that window

#### Scenario: A size
- **WHEN** the runs of size small reached their memory limit in 4 of 7 runs
- **THEN** the small row's verdict reads "reaches its memory limit in 4 of 7 runs: needs the next size"
