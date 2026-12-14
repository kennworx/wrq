## ADDED Requirements

### Requirement: Level series of a fake-engine run
A Docker-backed check under the gate SHALL run a fake TLA engine, which prints progress lines with
levels, distinct states and queue, through the real runner and coordinator, and SHALL read the
run's level series back from the coordinator's Store.

#### Scenario: Run past the cap with a runner restart
- **WHEN** the fake engine reports more levels than the Store's per-run cap and the runner restarts
  mid-run and reports its facts again
- **THEN** the Store holds at most the cap of rows for the run, in sequence order
- **AND** every record carries the resolution, no level is lost or counted twice, and the sizes add
  up to the distinct states of the last level
