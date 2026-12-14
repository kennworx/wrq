## ADDED Requirements

### Requirement: Distinguish a confirmed claim refusal

After cleanup, wrq SHALL cancel a CI Job whose exact-handle request verifiably completed without a task. It SHALL release the reservation, not warn that the task may remain claimed, and not read or publish a task conclusion for that Job. A missing task id or one-job exit code alone SHALL NOT prove a refusal.

#### Scenario: Another site already claimed the handle

- **WHEN** the one-job exits with complete refusal evidence and no evidence of a task of its own
- **THEN** wrq cleans up and settles the Job as cancelled, with no task conclusion lookup

#### Scenario: The fetch fails without a task id

- **WHEN** the one-job fails or the refusal evidence is missing or incomplete and there is no task id
- **THEN** wrq reports an error after cleanup
