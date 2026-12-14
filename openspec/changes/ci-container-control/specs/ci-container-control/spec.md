## ADDED Requirements

### Requirement: Control labelled CI containers

The runner SHALL provide a forge-neutral CI container control interface. Its Forgejo implementation SHALL discover task containers by their inspected wrq managed, component `ci-task`, job, host and runner labels, update their cpuset and CPU quota, freeze and unfreeze them, and read their latest retained samples. An empty matching set SHALL be a no-op. Forgejo cleanup SHALL retain its separate label and name-and-network discovery; control and sampling SHALL use labels only.

#### Scenario: Multiple task containers
- **WHEN** a task has multiple labelled containers and control updates or freezes it
- **THEN** each matching container receives the operation and containers of other jobs do not

#### Scenario: Mixed task container states
- **WHEN** a task has running, paused, created or exited labelled containers
- **THEN** freeze acts only on running containers and unfreeze acts only on paused containers

#### Scenario: A control operation fails partway
- **WHEN** a freeze or unfreeze fails while a container still needs that operation
- **THEN** the runner attempts to reverse the containers it already changed and reports any rollback failure
- **AND** a container that disappeared or changed state concurrently does not make the operation fail
- **AND** an unreadable state after a failed command identifies the indeterminate container, which is included in rollback reconciliation

#### Scenario: No task containers
- **WHEN** no container carries the task's ownership labels
- **THEN** update, freeze and unfreeze do nothing successfully and sampling returns no readings

#### Scenario: A limit-mode tests pool
- **WHEN** a CI job is admitted to a limit-mode tests pool
- **THEN** its task containers receive the pool cpuset and the profile's CPU quota
- **AND** without a pool their existing options are unchanged

#### Scenario: Workflow identity is available at admission
- **WHEN** a CI job starts with a known workflow id
- **THEN** its task containers carry the workflow label and its run figures use repository, workflow and job as their key, independent of branch

#### Scenario: Workflow identity is unavailable at admission
- **WHEN** workflow metadata is missing or unreachable
- **THEN** the job starts without a workflow label or figures grouping key and is counted at its declared CPUs
- **AND** wrq does not wait for metadata before starting it

#### Scenario: CI is never eligible for overload freeze
- **WHEN** a CI job is admitted
- **THEN** it carries the never-freeze eligibility marker

#### Scenario: An unlabelled docker step container
- **WHEN** a `uses: docker://` step starts its unlabelled step container
- **THEN** CI container control and sampling exclude it

#### Scenario: Sampling a task
- **WHEN** retained readings exist for labelled task containers
- **THEN** sampling returns those readings by container identity
