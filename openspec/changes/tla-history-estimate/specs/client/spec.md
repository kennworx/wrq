## ADDED Requirements

### Requirement: Comparison with earlier runs in status and the waiting line
For a running TLA job the `progress` record of `status` and `wait` replies SHALL carry a `comparison`
with earlier runs of the job's project, job and configuration: the job's level and its running time
at it, the running time of the newest earlier run that reached that level, with the difference and
its whole percentage, and the estimate from earlier runs. Only complete runs with the job's spec
and configuration hashes SHALL count, the job's own run SHALL NOT, and at most the five newest SHALL
be read; a run whose series was evicted SHALL be skipped. The text of `status` and of the
once-a-minute `wrq:` line SHALL show it in place of the single-run estimate, for example
`level 41, 9m12s (prev 7m05s, +30%), est 38m ±6m from 4 runs`, flagged `(coarse)` when the estimate
is; the spread SHALL be left out for a single run. With no comparable complete run the text SHALL
say there is no estimate and show no comparison. `--json` SHALL carry the whole comparison. The
single-run estimate SHALL stay in `progress.tla` and in the text only when the coordinator sent no
comparison.

#### Scenario: Four earlier runs
- **WHEN** a job is at level 41 after 9m12s, the newest comparable complete run reached level 41 after 7m05s, and four such runs estimate 38m ±6m
- **THEN** its status line ends `level 41, 9m12s (prev 7m05s, +30%), est 38m ±6m from 4 runs`

#### Scenario: No comparable complete run
- **WHEN** every earlier run of the configuration is partial, has another spec or configuration, or is the job's own
- **THEN** the line says no estimate and shows no level time, and `--json` carries the reason

#### Scenario: Faster than the previous run
- **WHEN** the job reached the level in less time than the previous run
- **THEN** the percentage is negative, such as `-10%`

### Requirement: Comparison with earlier runs on the TLA job page
The progress panel of a TLA job's page SHALL show, in its comparison slot, the runs of the job's
project, job name and configuration other than its own, newest first, each with its outcome, running
time and peak memory and disk, and a mark where its spec or configuration hash differs from the job's
(not comparable). The newest five complete comparable runs SHALL be chosen by default; any run, a not
comparable one included, SHALL be addable and any removable. For a running job the page SHALL show the
line `wrq status` shows and the peak memory and disk the estimate expects, with the number of runs it
rests on; with no comparable complete run it SHALL show the sentence that there is no estimate and
nothing else of the estimate. For the chosen runs the page SHALL overlay, over the levels, the time to
reach each level, the level size, the memory and the disk, and list each run's time at the level this
job has reached with the difference and ratio against it. A series with records that cover several
levels or come once a minute SHALL be drawn as steps and the page SHALL say so; a run whose series
retention dropped SHALL be marked and not drawn.

#### Scenario: Comparable and changed runs
- **WHEN** a configuration has two complete runs of the job's spec and one of a changed spec
- **THEN** the two are chosen and the third is listed marked not comparable and unchecked, and ticking it draws it dashed

#### Scenario: Coarse progress
- **WHEN** a chosen run's records each cover four levels
- **THEN** its line is flat across the four levels and a note says it is drawn as steps

#### Scenario: Nothing to compare
- **WHEN** the configuration has no other run
- **THEN** the panel says there is no earlier run and draws no chart
