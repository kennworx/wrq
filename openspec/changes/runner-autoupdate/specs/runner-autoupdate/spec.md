## ADDED Requirements

### Requirement: Opt-in scheduled runner updates

The combined runner SHALL continue its inexpensive configured checks when `[update].autoupdate` is off (the default) without automatically building or applying a version. While enabled and not held, it SHALL request builds only for a newer head with gate-green evidence. Check, build submission and apply preparation SHALL run off the coordinator loop.

#### Scenario: The checked head is not green

- **WHEN** a scheduled check returns a newer head with red or unknown gate status
- **THEN** it does not request a build

#### Scenario: Automation is held

- **WHEN** a durable update hold is set
- **THEN** the runner skips scheduled checks and does not start an automatic build or apply

### Requirement: Apply at a quiet moment

The runner SHALL use its normal apply path for an automatically built same-schema version only when no Job is starting or being admitted, no image build or prune apply is in flight, and no manual apply is in progress. It SHALL defer a busy apply, not a build. It SHALL require explicit operator confirmation for a schema-changing version and report the wait on the Runner updates page and in update status.

#### Scenario: Running work survives an automatic apply

- **WHEN** a same-schema build is staged and the runner reaches a quiet moment
- **THEN** the runner may switch without waiting for already running Jobs to finish

#### Scenario: Restart during an automatic update

- **WHEN** the runner restarts with a tracked build or an apply intent
- **THEN** it resumes from the durable records without duplicating a build or reapplying a successful version

### Requirement: Stop after consecutive failures

The runner SHALL persist consecutive failed automatic updates, including build failures, health failures and rollbacks. At the `[update].autoupdate_max_failures` threshold (a positive integer, default `3`), it SHALL stop automatic builds and applies and report the reason in update status and on the Runner updates page. Successful automatic apply, explicit unhold or accepted manual apply SHALL reset the count.

#### Scenario: Third consecutive failure

- **WHEN** the third consecutive automatic update fails under the default policy
- **THEN** subsequent scheduled checks do not start an automatic build or apply until an operator intervenes
