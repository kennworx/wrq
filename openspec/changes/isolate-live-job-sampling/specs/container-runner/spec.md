## ADDED Requirements

### Requirement: Independent live job sampling
The runner SHALL attempt a bounded read for each listed running job and publish successful readings without waiting for another job's read. A failed read SHALL preserve the last reading and its timestamp.

#### Scenario: One read blocks
- **WHEN** one job's read exceeds its deadline and another job's read succeeds
- **THEN** the other job receives its reading in that pass
- **AND** the blocked job reports a timeout without advancing its last reading
- **AND** the next pass does not start another read of the job while the timed-out read remains in flight
- **AND** a later pass incorporates its result with the original timestamp for containers still listed

#### Scenario: One running container has no rate
- **WHEN** a job has CPU rates from some but not all of its running containers
- **THEN** the runner reports their sum as a partial reading and names a container without a rate and why it is missing
