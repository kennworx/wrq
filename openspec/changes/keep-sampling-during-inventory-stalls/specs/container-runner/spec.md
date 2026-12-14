## ADDED Requirements

### Requirement: Live sampling while inventory refreshes
The runner SHALL bound how long a sampling pass waits for inventory and continue taking actual readings from its last listed containers if listing, discovery, or host metric reads have not finished. A reused listing SHALL NOT be used as evidence that a container exited.

#### Scenario: The next listing stalls
- **WHEN** a listing is delayed after the runner has sampled running jobs
- **THEN** readable containers in the last listing continue receiving readings with new measurement timestamps
- **AND** the runner does not start another listing while the previous refresh is outstanding

#### Scenario: Identify a stalled sampler stage
- **WHEN** the runner samples containers
- **THEN** its log records the pass start and end, inventory listing and discovery times, and individual read times or pending status without blocking the pass on log delivery
