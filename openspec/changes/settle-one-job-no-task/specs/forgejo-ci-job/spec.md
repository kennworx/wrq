## MODIFIED Requirements

### Requirement: Distinguish a confirmed claim refusal

After cleanup, wrq SHALL cancel a CI Job whose exact-handle request verifiably completed without a task. It SHALL release the reservation, not warn that the task may remain claimed, and not read or publish a task conclusion for that Job. A missing task id or one-job exit code alone SHALL NOT prove a refusal.

#### Scenario: Another site already claimed the handle

- **WHEN** the one-job exits with complete refusal evidence and no evidence of a task of its own
- **THEN** wrq cleans up and settles the Job as cancelled, with no task conclusion lookup

#### Scenario: One-job gives an info-only no-task report

- **WHEN** one-job normally exits 2 with an uninterrupted info-only poller launch, poller shutdown and `Error: no task received` transcript and no evidence of a task of its own
- **THEN** wrq cleans up, releases the reservation, and ends only the local Job as cancelled, without retrying or reading or publishing a task conclusion
- **AND** the job log explains that one-job found no task and warns that a task may remain claimed

#### Scenario: A predecessor prepared or cleaned the attempt before the switch

- **WHEN** the recovered attempt lacks a saved no-task decision but still has the qualifying transcript, possibly followed by the predecessor's cleanup warning, and no contrary task evidence
- **THEN** wrq settles the local Job as cancelled after cleanup, without treating the report as a confirmed claim refusal

#### Scenario: The fetch fails without a task id

- **WHEN** the one-job fails or the refusal evidence is missing or incomplete, and there is neither a complete info-only no-task report nor a task id
- **THEN** wrq reports an error after cleanup

## ADDED Requirements

### Requirement: Recover admitted one-jobs without replay

The coordinator SHALL recover a committed Forgejo admission after a runner version switch without starting a second one-job for the handle.

#### Scenario: One-job started before its reply was recorded

- **WHEN** a version switch occurs after admission and one-job start but before the coordinator recorded the start reply, and a stale Forgejo poll still lists that handle as waiting
- **THEN** the recovered coordinator observes the existing attempt and does not start another one-job
