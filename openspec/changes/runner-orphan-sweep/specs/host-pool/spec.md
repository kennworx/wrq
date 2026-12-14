## ADDED Requirements

### Requirement: Runner orphan reconciliation
The coordinator SHALL send each runner its active and explicitly retired attempt identities. Each runner SHALL persist these identities and sweep only its host's labelled resources after the orphan grace period. Active and locally accepted attempts SHALL be protected unless explicitly retired.

#### Scenario: A stale snapshot predates a start
- **WHEN** a runner accepts a start after the coordinator's active snapshot
- **THEN** the runner protects that attempt's resources until explicit retirement

#### Scenario: A coordinator retires an attempt
- **WHEN** the coordinator retires an attempt whose resources remain on its host
- **THEN** that runner's sweep can remove the labelled resources after the orphan grace period
