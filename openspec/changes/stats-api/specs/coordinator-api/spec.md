## ADDED Requirements
### Requirement: Stats of the ended jobs
`GET /api/stats` SHALL answer `{window, runs, names, sizes}` computed from the jobs that have ended or paused after running, within the optional `window` (`1h`, `24h`, `7d` or `all`, the default; any other value is refused with 400) counted from each job's end, and matching the optional `project`, `kind` and `outcome` filters. `names` SHALL hold a row per kind and job name, the largest waste first, and `sizes` a row per size (`small`, `medium`, `big`, then `container`). A row SHALL carry the number of runs, the count of runs per outcome, the median declared memory, the largest, median and 95th percentile peak memory (GiB), the declared over the largest peak (null when no run used memory), the declared CPUs and largest peak CPU use, the median, 95th percentile and largest running time and the size's time cap (seconds), the median, 95th percentile and largest queue wait (null when no run has one), and the waste: declared minus the largest peak, times the median running time, in GiB-hours. A percentile SHALL interpolate between the two nearest ranks. A job that never ran SHALL not count.

#### Scenario: Declared against used memory
- **WHEN** a container job named `gate` ended three times declaring 8 GiB with peaks of 1.0, 1.3 and 1.2 GiB
- **THEN** its row has `declared_gib` 8, `peak_max_gib` 1.3 and `ratio` 8 / 1.3

#### Scenario: A window and a filter
- **WHEN** four jobs ended, one of them two hours ago, and `window=1h&outcome=passed` is asked
- **THEN** `runs` counts only the passed jobs that ended in the last hour
