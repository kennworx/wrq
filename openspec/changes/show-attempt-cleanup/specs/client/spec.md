## ADDED Requirements

### Requirement: Cleanup in client views
The coordinator SHALL distinguish a known ended attempt awaiting cleanup from a running job in status and listing responses, without returning an early verdict or releasing resources early.

#### Scenario: Cleanup is blocked after the attempt exits
- **WHEN** the runner has recorded the attempt's end but resource cleanup is incomplete
- **THEN** `wrq status` and `wrq ls` report Cleaning up and do not report missing live CPU readings
