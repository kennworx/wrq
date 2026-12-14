## ADDED Requirements

### Requirement: Guard a planned runner restart

The local planned Quadlet restart SHALL confirm a durable manual queue hold before checking
for active Forgejo one-jobs and SHALL NOT release that hold automatically.

#### Scenario: A Forgejo one-job is active

- **WHEN** a running or stopping Forgejo one-job is listed after admission is held
- **THEN** the command names it and refuses to restart the unit, leaving its stream and hold intact

#### Scenario: The replacement becomes ready

- **WHEN** no Forgejo one-job is active and both the hold and active-job list are confirmed
- **THEN** the command restarts the local unit and reports success only after a replacement container reports readiness and the original hold is still in force

#### Scenario: Proof is unavailable

- **WHEN** the hold or active-job list cannot be confirmed
- **THEN** the command does not restart the unit
- **AND** if a restart was issued but readiness under the same hold cannot be confirmed, reports failure without releasing admission
