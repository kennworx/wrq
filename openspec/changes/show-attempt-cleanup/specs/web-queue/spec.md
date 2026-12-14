## ADDED Requirements

### Requirement: Cleanup in the queue and job page
The queue SHALL distinguish jobs awaiting cleanup after their attempt ends from jobs still running, and the job page SHALL NOT present live CPU readings as missing for those attempts.

#### Scenario: Resource removal is slow
- **WHEN** a job's attempt has ended and is awaiting cleanup
- **THEN** the queue lists it under Cleaning up instead of Running and the job detail identifies that state
