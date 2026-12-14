## ADDED Requirements

### Requirement: Forge claim model

The project SHALL check competing forge claims before implementing multi-site forge adapters.

#### Scenario: Check safety and its actor policy boundary
- **WHEN** the short model suite runs
- **THEN** it typechecks and simulates the forge claim model with at-most-once execution and no late report after forge closure
- **AND** directed traces cover loser cancellation and cleanup, handle expiry and restart grace, partition recovery, independent ledger capacity for both claim paths, and the difference between unchanged, stale, changed, unchecked, and forge-restricted assignment scopes

#### Scenario: Check progress
- **WHEN** the deep forge claim check runs
- **THEN** TLC checks both claim paths for one matching task with an eventually available, accepting site, including stale sightings and ephemeral withdrawal but excluding cancellation and suppression of a still-waiting handle
- **AND** the task is eventually claimed under strong fairness of admission and claiming and weak fairness of fresh polling and exact-handle start
- **AND** a recovered loser cancels and cleans up under weak fairness of refusal and cleanup
