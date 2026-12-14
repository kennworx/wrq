## ADDED Requirements
### Requirement: Bounded deploy drain
Unless forced, deploy SHALL hold admission while waiting for running jobs (default 30 minutes, zero unlimited). Queue status SHALL show the hold's reason, age, limit and time left.
#### Scenario: The hold expires first
- **WHEN** the hold reaches its limit
- **THEN** admission resumes without stopping jobs; deploy does not switch, and deploy and queue status report the expiry
#### Scenario: Jobs finish first
- **WHEN** jobs finish while deploy still owns an unexpired hold
- **THEN** deploy can request its target-bound switch and releases its hold on completion
#### Scenario: Publication outlasts the hold or the client
- **WHEN** a candidate has been copied but its guarded request loses the hold, finds the queue no longer drained, or never arrives
- **THEN** neither startup nor ordinary reload may select that candidate, even without client cleanup
