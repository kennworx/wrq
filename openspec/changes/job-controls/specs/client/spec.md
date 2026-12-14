## ADDED Requirements

### Requirement: Job control commands

The client SHALL implement `wrq tla pause`, `freeze`, `unfreeze`, `hold [--reason TEXT]` and
`release`, each taking a job id and sending the verb of the same name. `status` and `ls` SHALL mark a
frozen job `frozen` and a held job `held` with its reason, and a queued held job's waiting line SHALL
say it waits for its release.

#### Scenario: Status shows a hold
- **WHEN** a queued job was held with a reason
- **THEN** `wrq status` shows `held (reason)` and its position waits for its release
