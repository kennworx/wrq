# host-pool Specification

## Purpose
Place a global queue across eligible hosts while preserving each host's admission
rules and local ownership of Docker attempts, logs and cleanup.

## Requirements

### Requirement: Pure host eligibility and placement
The coordinator SHALL hold a global queue and a ledger per configured host. A host
SHALL be eligible only when kind, platform and capacity fit. The earliest eligible
job SHALL use the least loaded eligible host, preferring declared persistent
volumes within a configurable margin. TLA jobs SHALL retain their original host.

#### Scenario: Mixed platforms
- **WHEN** a container job omits platforms in a mixed-platform pool
- **THEN** submission is refused naming platforms and the pool's platforms

#### Scenario: One platform
- **WHEN** platforms is absent in a pool sharing one platform
- **THEN** it means that platform

#### Scenario: Resume on its owning host
- **WHEN** a paused TLA job is explicitly resumed
- **THEN** the coordinator verifies the checkpoint on `Job.host`, rejects a missing remote checkpoint even if a local copy exists, and queues the fresh attempt first on that host without interrupting running jobs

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

### Requirement: Preserve single-host operation
The existing wrq serve and operator instructions SHALL continue working unchanged.

#### Scenario: Existing configuration
- **WHEN** a container job without platforms runs on the combined single-host service
- **THEN** it is submitted and run as before

### Requirement: Acknowledge runner retention protection
Runners SHALL keep accepted checkpoint identities until the coordinator explicitly
retires them after final observation. A snapshot SHALL NOT retire starts it predates.
Explicit retirement SHALL permit expired checkpoint/input pruning.
Archive publication and pruning SHALL exclude each other while other attempts'
observation and cancellation remain available during a build.

#### Scenario: Retire an observed paused checkpoint
- **WHEN** a coordinator explicitly retires a paused checkpoint after resume succeeds or cancellation
- **THEN** historical checkpoint metadata does not prevent expired file pruning

#### Scenario: Stop another attempt during a build
- **WHEN** one start is building its image
- **THEN** another attempt can be observed and cancelled without waiting for the build

### Requirement: Privileged host eligibility
A privileged job SHALL require per-service job-file consent and the chosen
host's `allow_privileged` flag. Submission SHALL refuse a job if no pool host
permits privileged services, with an error naming `allow_privileged`.

#### Scenario: Only one host permits privilege
- **WHEN** a privileged job is submitted to a pool with one permitting host
- **THEN** only that host is eligible and service consent is still required
