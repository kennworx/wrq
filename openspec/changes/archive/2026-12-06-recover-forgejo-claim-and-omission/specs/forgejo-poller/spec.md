## ADDED Requirements

### Requirement: Recover a queued job withdrawn on omission

When a later poll lists a waiting handle again, the coordinator SHALL allow a Job cancelled solely by a complete omission before admission to requeue at its original id, subject to normal intake rules. Eligibility SHALL survive restart, handle expiry while the Job is retained, and Job eviction while its handle is recorded. Explicit cancellations and jobs that reached admission SHALL NOT be eligible for this recovery.

#### Scenario: A stale poll omits a waiting handle

- **WHEN** a complete poll omits a queued handle and a later poll lists it as waiting
- **THEN** wrq can requeue the withdrawn Job without creating a second Job for the handle

#### Scenario: A manually cancelled job is listed again

- **WHEN** Forgejo lists an explicitly cancelled handle as waiting
- **THEN** it does not requeue the cancelled Job
