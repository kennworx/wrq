## ADDED Requirements

### Requirement: Progress resolution of a level series
The supervisor SHALL run tlx with `-progress`, so tlx prints progress every ten seconds, and
SHALL keep its own ten second heartbeat. It SHALL parse every output line for progress, and
SHALL decide that tlx stopped from the filesystem snapshot, not from a log line. TLC prints
progress once a minute and SHALL be recorded at that resolution. Every level-series record
SHALL carry its resolution in milliseconds and a `coarse` flag, true when the engine prints
progress less often than tlx's ten seconds.

#### Scenario: tlx level times
- **WHEN** the supervisor starts tlx
- **THEN** the command contains `-progress` and the records carry a resolution of 10,000 and `coarse` false

#### Scenario: TLC level times
- **WHEN** TLC prints its once-a-minute progress lines, one revealing several levels
- **THEN** each record carries a resolution of 60,000 and `coarse` true
- **AND** a line revealing several levels is one record covering the range

### Requirement: One series across pause and resume
A paused and resumed check SHALL have one level series: the resumed attempt's records are appended
after the earlier attempts', its running time continues from the pause, a resume marker begins
its part, and no depth range or fact sequence is recorded twice, including when the runner
reports the resumed attempt's facts again.

#### Scenario: Pause at the cap and resume
- **WHEN** a run stops at its cap with a kept checkpoint and is resumed
- **THEN** the series holds the paused part unchanged, one resume marker, then levels that start after the paused part's last depth
- **AND** the sizes of the levels add up to the distinct states of the last level
