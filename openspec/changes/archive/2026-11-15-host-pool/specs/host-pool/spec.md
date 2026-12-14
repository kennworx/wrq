## ADDED Requirements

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

#### Scenario: Checkpoint publication precedes observation
- **WHEN** maintenance publishes a checkpoint before the coordinator records it
- **THEN** pruning protects active attempt identities, explicit checkpoint references and their input archives, including after log expiration and restart

### Requirement: Preserve single-host operation
The existing wrq serve and operator instructions SHALL continue working unchanged.

#### Scenario: Existing configuration
- **WHEN** a container job without platforms runs on the combined single-host service
- **THEN** it is submitted and run as before
