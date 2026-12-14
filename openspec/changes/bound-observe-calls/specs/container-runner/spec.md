## ADDED Requirements

### Requirement: Observation never waits on a Docker call that does not return
The runner SHALL end every child process it starts to call Docker or to observe the host (`docker`,
`df`, `sysctl`) at a deadline, for sure: at the deadline the child SHALL be killed with KILL, by the
runner itself or by `timeout -k`, whether or not it ignores TERM. A child the runner kills itself
SHALL be waited for, so that none is left running or defunct. Reads of Docker (`inspect`, `ps`,
`info`, listings) SHALL have a deadline of 30 seconds and a `docker stats` call five. A call that
misses its deadline SHALL be an error of that call alone. The usage of the containers SHALL be
sampled apart from the polls that record exits and admit jobs, and a poll SHALL read the last usage
the sample kept without calling `docker stats`.

#### Scenario: A stats call never returns and ignores TERM
- **WHEN** `docker stats` never answers and ignores TERM while one job's container has exited and another job waits for the freed CPU
- **THEN** the exited job ends and the waiting job starts without waiting for the stats call
- **AND** the stats call is killed at its deadline and no process of it is left

#### Scenario: A sample gets no answer
- **WHEN** a sample gets no `docker stats` answer for a running container
- **THEN** the job's previous live and peak usage stay
