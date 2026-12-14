## MODIFIED Requirements

### Requirement: Commands and scope
The client SHALL implement run, submit, wait, status, ls, cancel and tla resume. Status and ls SHALL
support readable text and --json. Status and ls default to the current worktree; --all removes
that scope. Cancel without an id SHALL select the latest job in the caller's worktree; cancel --all
SHALL be refused. Cancel, priority, pause and resume SHALL refuse another worktree's job with
`job <id> belongs to worktree <worktree>`. A request without a worktree SHALL be treated as the
owner/Manager class for now. Run SHALL submit and wait; wait SHALL replay retained stdout and stderr
from the beginning. TLA resume SHALL accept an id and optional --size, --timeout and --memory overrides.

#### Scenario: Address a job
- **WHEN** cancel receives an id belonging to another worktree
- **THEN** it refuses with `job <id> belongs to worktree <worktree>` and exit code 64

#### Scenario: Owner class request
- **WHEN** a job control request omits its worktree
- **THEN** it is treated as the owner/Manager class without a credential for now

#### Scenario: Cancel all worktrees
- **WHEN** the client receives `cancel --all`
- **THEN** it refuses until a Manager credential exists

### Requirement: Foreground ownership
Run SHALL renew a durable lease; an expired lease SHALL cancel its job. A wait that renews a lease
SHALL carry the caller's worktree and SHALL refuse another worktree's job with `job <id> belongs to
worktree <worktree>` and exit code 64. A wait without a lease remains an open read. A request without
a worktree is treated as the owner/Manager class for now. Acquiring a foreground lease on an existing
live job SHALL apply the same worktree check before changing the job or its references. Interrupting run SHALL cancel it;
interrupting wait SHALL never cancel it. Progress SHALL be printed on stderr with a wrq: prefix once
per configured interval (default one minute). The host SHALL refuse run for TLA and Quint by default
and direct the caller to submit and wait; host config MAY disable refusal.

#### Scenario: Renew another worktree's lease
- **WHEN** a wait with a lease names a job of another worktree
- **THEN** the coordinator refuses it without renewing the lease
- **AND** a wait without a lease can still read that job

#### Scenario: Restart the coordinator
- **WHEN** a run client reconnects before the coordinator's default lease grace (660 s) expires
- **THEN** its lease is renewed and the job continues

#### Scenario: Foreground model checking
- **WHEN** run selects a TLA job and host policy uses the default refusal
- **THEN** it refuses with advice to use submit and wait
