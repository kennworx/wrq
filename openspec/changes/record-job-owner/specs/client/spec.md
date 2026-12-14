## ADDED Requirements

### Requirement: Job owner label

The client SHALL record the owner name set by `wrq config set owner NAME`, or default to the client host's login name when known. The coordinator SHALL retain it as optional `Source.owner` metadata. The runner SHALL put the recorded owner on each of the job's containers as `wrq.source.owner`. The label SHALL NOT grant permissions or change scheduling.

#### Scenario: Configured owner

- **WHEN** a client with `owner` set submits a job over HTTP or Docker exec
- **THEN** the job retains that name instead of the login name and `wrq status` and the job page display it
- **AND** the job's containers carry the same value in `wrq.source.owner`

#### Scenario: Login variables are absent

- **WHEN** no owner is configured and the client environment supplies no login name
- **THEN** the client uses the local account name if the OS can resolve it

#### Scenario: Shared model job

- **WHEN** another worktree submits the same inputs and reuses the model job
- **THEN** status keeps the job's recorded owner even when it displays the other worktree's reference

#### Scenario: No recorded owner

- **WHEN** an older job or a submission without an owner is read
- **THEN** it has no recorded owner and no owner is inferred on the runner
