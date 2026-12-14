## ADDED Requirements

### Requirement: Reason for an unavailable live CPU reading
Status SHALL name why a live CPU reading is unavailable and retain the age of the last reading when known.

#### Scenario: The sampler reported a failure
- **WHEN** a running job has no new CPU reading because its read timed out
- **THEN** status text names the timeout and JSON reports it in `cpu_reading_reason`
