## ADDED Requirements

### Requirement: Progress in status and the waiting line
`status` and `wait` replies SHALL carry, on each job, a `progress` record: for a queued job its
position in the global queue and what it waits for (the ledger's reason, per host in a pool), for a
running TLA or Quint job the depth, generated, distinct and queue counters of its latest level and
the estimate of its level series. `status` SHALL print it after the job's line as text and
SHALL include it unchanged with --json; `ls` SHALL not work it out. The once-a-minute `wrq:` line
SHALL name a queued job's position and obstacle, and append a running TLA job's text to its elapsed
time. The text SHALL give the distinct states with a unit and one decimal and the time left, for
example `12.4M distinct states, eta 9m`; a TLC (coarse) estimate SHALL be flagged and a withheld
estimate SHALL say why in place of the time.

#### Scenario: A running TLA job
- **WHEN** `wrq status` lists a running TLA job whose queue has been shrinking for several levels
- **THEN** its line ends with the distinct states and the time left, such as `12.4M distinct states, eta 9m`
- **AND** `--json` carries `progress.tla` with the counters and the `eta` estimate

#### Scenario: A queued job
- **WHEN** a job waits behind a holder of every CPU
- **THEN** `status` and the waiting line give its position and `waiting for CPUs`

#### Scenario: Too early for an estimate
- **WHEN** the series has fewer than six levels
- **THEN** the text gives the distinct states and says no estimate is available yet
