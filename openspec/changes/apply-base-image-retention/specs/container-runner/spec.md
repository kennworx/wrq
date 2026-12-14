## ADDED Requirements

### Requirement: Engine-local image prune fence

The system SHALL durably record active, released and ambiguous fences in a shared engine-local mount. Records SHALL identify the versions, epoch, owner and creation time. On a configured single host, opaque Compose and Forgejo intake SHALL reserve the local engine before enqueueing and defer when it has an active or ambiguous fence. Known-disjoint jobs SHALL proceed. Releasing an old reservation SHALL NOT clear a newer epoch. Base image apply SHALL reserve at most four exact versions per batch on the selected engine, refuse while live image references are unknown, recheck eligibility, and release only upon acknowledgement of the batch's terminal report or explicit operator clearance.

#### Scenario: A late pin meets an outstanding fence

- **WHEN** a coordinator receives a job with unknown image references and its local engine is fenced
- **THEN** the coordinator does not enqueue the job, even after restarting or when another coordinator wrote the fence

#### Scenario: A pool coordinator is configured with a fence mount

- **WHEN** a pool coordinator configured with a fence mount receives opaque intake
- **THEN** it accepts only after all eligible runners acknowledge their reservations, and a deadline by itself does not release them

#### Scenario: An operator clears ambiguous intake

- **WHEN** a held intake reservation blocks apply
- **THEN** apply names the record, and the operator can use `--clear-intake` on that host after verifying engine quiescence
- **AND** clearance refuses detected in-flight builds or jobs that could name the versions, identifies the blocking job, and otherwise records clearance without deleting images or reopening the epoch

#### Scenario: The selected pool runner loses its prune reply

- **WHEN** a pool runner accepts a prune batch but no terminal report reaches the coordinator
- **THEN** the batch stays fenced across coordinator restart, and only operator clearance after verifying engine quiescence releases it

#### Scenario: An operator clears an ambiguous fence

- **WHEN** the operator verifies engine quiescence and clears the host-specific request
- **THEN** the system records its release and reports the versions cleared; a deadline by itself does not release it
