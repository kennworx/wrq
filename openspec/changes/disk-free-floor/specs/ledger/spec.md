## ADDED Requirements

### Requirement: No admission under the disk floor

While a filesystem the runner reported has less free space than its floor, the ledger SHALL admit no
job, and a waiting job's reason SHALL be `disk space`. Running and frozen jobs SHALL NOT be
touched. A ledger with no report SHALL admit as before.

#### Scenario: The disk fills and frees

- **WHEN** a job waits and the runner reports 49 GiB free of 100 GiB, then 50 GiB free
- **THEN** the job is not admitted at the first report and is admitted at the second
