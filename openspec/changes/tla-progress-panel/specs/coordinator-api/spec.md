## ADDED Requirements

### Requirement: TLA progress on the job detail
The detail record of a TLA or Quint job SHALL carry a `tla` block: `running_s` (running time over all attempts, which is what the cap applies to: the earlier
attempts' plus this one's, never behind the latest level), `levels` (one row per level with
counters, as `[running seconds, depth, generated, distinct, queue]`, heartbeat and other markers
left out), `progress` (the latest counters and the estimate, or null before the first level),
`estimate_note` (the sentence for a withheld estimate, else null), `coarse` (whether the latest
level is coarse), `cap_s` (the time cap: a resume's timeout, else the size's) and `probe` (the
attempt's probe, or null). Other jobs' records and the plain list SHALL not carry it.

#### Scenario: A running TLA job
- **WHEN** a client reads the detail of a running TLA job with twelve levels
- **THEN** `tla.levels` has twelve rows, `tla.progress` holds the latest counters and the estimate, and `tla.cap_s` is the size's cap

#### Scenario: A resumed job
- **WHEN** a job paused at 300 s of running time is resumed and has run for 7 s
- **THEN** `tla.running_s` is about 307, while the record's `elapsed_s` is this attempt's 7

#### Scenario: Before the first level
- **WHEN** a client reads a TLA job that has reported no level
- **THEN** `tla.levels` is empty and `tla.progress` is null
