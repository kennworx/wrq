## MODIFIED Requirements

### Requirement: Commands and scope
The client SHALL implement run, submit, wait, status, ls, cancel and tla resume. Status and ls SHALL support readable text and --json and default to the current worktree; --all removes that read scope. Cancel without an id SHALL select the latest job in the caller's worktree. Cancel, priority, pause and resume SHALL enforce the worktree check. Run SHALL submit and wait; wait SHALL replay retained stdout and stderr from the beginning. TLA resume SHALL accept an id and optional --size, --timeout and --memory overrides.

#### Scenario: Address another worktree's job
- **WHEN** a job control receives an id belonging to another worktree without an applicable, valid Manager credential
- **THEN** it refuses with `job <id> belongs to worktree <worktree>` and exit code 64

#### Scenario: A worktree is omitted
- **WHEN** the Manager credential file is configured and a cancel, pause or resume request omits its worktree without a valid credential
- **THEN** it is refused rather than treated as the Manager

## ADDED Requirements

### Requirement: Manager job controls
The coordinator SHALL verify the presented Manager credential using its operator-provisioned private file before authorizing a Manager control. Cancel, pause and resume SHALL keep their existing job-kind and phase rules. The credential SHALL NOT enter job files, job environment, job mounts or job output. Managed controls SHALL record the action in the job note and coordinator audit log without the credential.

#### Scenario: An authorized cancel across worktrees
- **WHEN** the Manager presents a valid credential and cancels another worktree's job
- **THEN** the coordinator cancels the job and records `cancelled by the Manager`

#### Scenario: Bulk cancellation is scoped
- **WHEN** the Manager uses `cancel --all` with a valid credential
- **THEN** only live jobs of the selected worktree or exact project are cancelled
- **AND** an absent or ambiguous scope is refused
- **AND** Forgejo CI uses the exact displayed project (the resolved name or unresolved repository ID label)

#### Scenario: Lost bulk cancellation reply
- **WHEN** a dispatched bulk cancellation loses its reply
- **THEN** the CLI reports an unknown outcome without replaying the cancellation

#### Scenario: Cancellation is a no-op
- **WHEN** an authorized cancellation does not change the job
- **THEN** it leaves the job note unchanged and emits no cancellation audit entry

#### Scenario: No credential or a wrong credential
- **WHEN** a credential is missing, unreadable or wrong
- **THEN** the ordinary worktree policy applies and `cancel --all` is refused
