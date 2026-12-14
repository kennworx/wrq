## ADDED Requirements

### Requirement: Reconcile a verified Gitea claim

When explicitly called, the reconciliation helper SHALL use the capacity-one ephemeral daemon's structured `task started` record to identify the job and task. It SHALL verify the job's repository and compatible labels through the configured Gitea API. The launch target and daemon exit code SHALL NOT be used as claim evidence. This helper does not enable a Gitea lifecycle in production.

#### Scenario: A compatible subset takes the runner

- **WHEN** the runner for `[wrq-ci, cpu-1, mem-2]` starts a different job requesting only `[wrq-ci]`
- **THEN** wrq attributes the reservation to the job in the claim record and sizes it using the verified subset's defaults, not the launch target's labels

#### Scenario: The verified job needs less than the maximum grant

- **WHEN** a verified claim fits a smaller allocation
- **THEN** the helper applies limits to live containers and future creates, and confirms the live CPU quota before freeing ledger capacity
- **AND** if verification or the limit update is unconfirmed, including when an acknowledged update leaves the CPU quota unchanged, the full reservation stays held

### Requirement: Reserve before launching a Gitea runner

A launch SHALL require a queued candidate with no older eligible queued label subset and a grant sufficient for any job that could take the runner. Eligibility and size interpretation SHALL use Gitea's case folding. It SHALL offer exactly the candidate's labels via one ephemeral registration and use the filtering socket.

#### Scenario: A blocked subset uses the default sizes

- **WHEN** a candidate requests `cpu-1` and `mem-2` and an eligible subset may omit both size labels
- **THEN** launch requires the existing default four CPUs and eight GiB rather than the candidate's smaller demand

### Requirement: Withdraw an idle registration

The withdrawal helper SHALL require the caller to supply registration-specific no-claim evidence and hold a fence against new claims, plus a confirmed departure from the queue or lapsed admission. A 404 is not proof of departure. With unknown claim state the helper SHALL return `Gitea runner retained, claim unknown` without deleting the registration or releasing its grant.

#### Scenario: Gitea rejects a withdrawn idle runner

- **WHEN** a deleted idle runner exits one and reports that it is unregistered without reporting a task start
- **THEN** that is withdrawal evidence, not a workflow failure
