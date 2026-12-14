## ADDED Requirements

### Requirement: Exact named failure
Named must-fail expectations SHALL match the violated property-name field in a supported checker diagnostic, never surrounding diagnostic words or source locations.

#### Scenario: Expected name appears in diagnostic scaffolding
- **WHEN** the expected property is Invariant and the checker reports that invariant Safety is violated
- **THEN** the outcome is unexpected

### Requirement: Preserve legacy admission demand
A queued TLA job restored without a retained selected size SHALL recover that size from its ledger demand before admission.

#### Scenario: Upgrade a queued job
- **WHEN** an older queued record has no optional client size and its ledger retained Medium
- **THEN** the job is admitted as Medium and uses that size's time cap

### Requirement: Independent cap enforcement
Output backpressure SHALL NOT prevent stopping the engine at its cap or writing final facts. Forwarding SHALL use bounded memory and a bounded final drain; truncated streaming SHALL be recorded while preserving the full engine log.

#### Scenario: Blocked stdout
- **WHEN** the engine emits more than the supervisor stdout pipe can hold and the reader stops draining it
- **THEN** the supervisor stops the engine at its cap and saves final facts without waiting for the reader

### Requirement: Fresh explicit attempts
Resubmitting noncacheable TLA content SHALL preserve the content id and commit a distinct attempt identity before admission. Recovery and every log interface SHALL address that identity, including after previous attempt retention.

#### Scenario: Resubmit an ended error
- **WHEN** an error result is resubmitted and the coordinator restarts before admission
- **THEN** a new attempt executes instead of replaying the ended attempt

#### Scenario: Recover current attempt after retention
- **WHEN** the runner settles a resubmitted attempt before the coordinator saves its observation and the attempt is evicted at restart
- **THEN** the coordinator recovers that attempt's retained outcome rather than an earlier attempt's outcome
