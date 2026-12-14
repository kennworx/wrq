## ADDED Requirements
### Requirement: Host totals in the stats answer
`GET /api/stats` SHALL carry `totals` for the jobs that ended within the window, whatever the `project`, `kind` and `outcome` filters: the GiB-hours reserved (declared memory over the running time) and used, the share of the reserved memory never used (null when nothing was reserved), the CPU-hours reserved, used and idle (the host's CPUs over the window minus those reserved, never below zero), the CPUs and hours counted, and the shares of those hours in which at least one job waited for memory (`memory_bound`) and for CPUs (`cpu_bound`); a pool job whose reason names memory on any host counts as waiting for memory. Only runs whose CPU and memory use was metered SHALL count. The coordinator SHALL meter a job's use by adding, at each observation of its attempt, the CPU and memory read for the time since the last one (at most 30 seconds), and SHALL note, at least every 5 seconds while a job waits, whether it waits for memory or for CPUs.

#### Scenario: Reserved against used
- **WHEN** a metered job declared 8 GiB, ran an hour and used 2 GiB on average
- **THEN** it adds 8 GiB-hours reserved and 2 GiB-hours used

#### Scenario: Bound by memory
- **WHEN** jobs waited for memory from hour 1 to hour 3 and from hour 2 to hour 4 of a ten-hour window
- **THEN** `memory_bound` is 0.3

#### Scenario: Filters leave the host alone
- **WHEN** `project=other` is asked
- **THEN** `runs` counts only that project's jobs and `totals` counts the host's
