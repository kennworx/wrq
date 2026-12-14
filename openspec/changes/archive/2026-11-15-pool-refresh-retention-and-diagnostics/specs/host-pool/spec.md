## MODIFIED Requirements

### Requirement: Local runner execution
Each host SHALL run a runner which starts, pins, observes and cleans up attempts
locally. The coordinator SHALL forward the content-addressed archive only at
placement using versioned JSON over Docker exec, with no additional network port.
Service roles SHALL exclude each other from the same state directory.

#### Scenario: Coordinator reconnects
- **WHEN** a start reply is lost after an attempt was saved
- **THEN** retransmission observes that attempt without executing another

#### Scenario: State-directory ownership
- **WHEN** another service owns a runner's configured state directory
- **THEN** the runner refuses startup before opening its socket or touching Docker

## ADDED Requirements

### Requirement: Runner retention references
The coordinator SHALL send each runner the active attempt identities awaiting
observation and current checkpoint references owned by jobs on that host. Runners
SHALL keep referenced checkpoints and their input archives. Unreferenced expired
checkpoints SHALL be eligible for age and disk-floor pruning. Snapshot refresh
SHALL expire paused log snapshots without changing their final state, outcome or
checkpoint.

#### Scenario: Checkpoint publication precedes observation
- **WHEN** maintenance publishes a checkpoint before the coordinator records it
- **THEN** pruning protects the active attempt identity and its input archive, including after log expiration and restart

#### Scenario: A current checkpoint is retired
- **WHEN** a resumed job succeeds or a paused job is cancelled
- **THEN** the coordinator removes its current checkpoint reference from the owning runner
- **AND** later maintenance can prune the retired checkpoint and its input archive

#### Scenario: A paused log expires
- **WHEN** runner log retention expires a paused attempt
- **THEN** the coordinator expires its HTTP log snapshot without changing the paused outcome or checkpoint
