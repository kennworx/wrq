## ADDED Requirements

### Requirement: Retire attempt CPU quota slices without stopping the runner

The runner SHALL request quota slice removal only after the attempt ends and its containers are removed. The helper SHALL kill leftover processes only within the verified owned slice and stop the slice only when empty.

#### Scenario: Removal refused

- **WHEN** the helper refuses a removal request
- **THEN** the runner logs the refusal, leaves removal pending and retries with bounded backoff without exiting

#### Scenario: Helper disabled with saved quota state

- **WHEN** the runner starts without the quota socket and an ended attempt has a saved quota slice
- **THEN** the runner starts and retires the saved slice record during cleanup without contacting the helper
