## ADDED Requirements

### Requirement: A CI run always ends and frees its slot
A CI run SHALL end by itself when its container is no longer running or no longer exists, even
if the log follower does not return, and SHALL end at most `WRQ_CI_TIMEOUT` seconds (default 3600)
after its container launch began (the `compose run` that builds it). A run ended by the cap SHALL be cleaned up by its label and
reported `FAILED (timeout)`. Every end SHALL release the run's CI slot once its remote resources are gone.

#### Scenario: the container vanishes while the follower waits
- **WHEN** no container of the run exists and the log follower keeps waiting
- **THEN** the follower is stopped, the run fails with its container's status lost, and the slot is released

#### Scenario: the run outlasts the cap
- **WHEN** the container keeps running past `WRQ_CI_TIMEOUT`
- **THEN** the run is killed, its resources removed by label, the report says `FAILED (timeout)` and the slot is released

#### Scenario: the final status read hangs
- **WHEN** the container's state cannot be read and `docker wait` does not return
- **THEN** the run still ends at `WRQ_CI_TIMEOUT` as above
