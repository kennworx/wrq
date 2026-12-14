## ADDED Requirements

### Requirement: Estimate from earlier runs of the same configuration
The TLA kind SHALL give, as a pure function of a run's level series and the earlier runs of its
project, job and configuration, the remaining running time and the peak memory and disk of the run.
Only complete earlier runs whose spec and configuration hashes equal the run's SHALL count. Each SHALL
be read at the level the run has reached, taken from the first level record whose range reaches it,
so a record covering several levels is a step and never an invented point: its remaining running time
from there SHALL be scaled by the run's running time at that level over that run's. Its peak memory
and disk SHALL be the larger of the run's own so far and the run's still ahead in the earlier run's
series. Each value SHALL be the mean over the runs used with the distance to the farthest run, and
the estimate SHALL carry the number of runs it rests on and be flagged `coarse` when a time it rests
on comes from an engine that prints progress less often than tlx's ten seconds. An earlier run that
never reached the level, or reached it in no running time, SHALL be left out. It SHALL give no
estimate, and a message saying why, when no run counts, when the run has fewer than six levels, and
when no running time has passed at its level. The live estimate SHALL NOT decide a job's size.

#### Scenario: One earlier run
- **WHEN** a run is at level 10 after 150 s and a complete comparable run reached level 10 after 100 s and ended at 250 s
- **THEN** the remaining time is 225 s, from one run, with a spread of 0

#### Scenario: Several runs
- **WHEN** two earlier runs give 100 s and 20 s
- **THEN** the estimate is 60 s ±40 s from 2 runs

#### Scenario: No comparable complete run
- **WHEN** every earlier run is partial or has a changed spec or configuration
- **THEN** no estimate is given and nothing else is shown

#### Scenario: Mixed resolutions
- **WHEN** an earlier run's record covers levels 7 to 12 and the run is at level 8
- **THEN** the earlier run's time at level 8 is that record's time and the estimate is flagged `coarse`
