## MODIFIED Requirements

### Requirement: Commands and scope
The client SHALL implement run, submit, wait, status, ls, cancel and tla resume. Status and ls SHALL
support readable text and --json. Status and ls default to the current worktree; --all removes
that scope. Cancel without an id SHALL select the latest job in the caller's worktree; cancel --all
SHALL be refused. Cancel, priority, pause and resume SHALL refuse another worktree's job with
`job <id> belongs to worktree <worktree>`. A request without a worktree SHALL be treated as the
owner/Manager class for now. Run SHALL submit and stream retained stdout and stderr from the
beginning. Wait SHALL stream retained stdout and stderr from the beginning for a live job or when
requested with `--replay`. For an already ended job, wait SHALL report its outcome without reading
its log by default.
TLA resume SHALL accept an id and optional --size, --timeout and --memory overrides.

#### Scenario: Address a job
- **WHEN** cancel receives an id belonging to another worktree
- **THEN** it refuses with `job <id> belongs to worktree <worktree>` and exit code 64

#### Scenario: Owner class request
- **WHEN** a job control request omits its worktree
- **THEN** it is treated as the owner/Manager class without a credential for now

#### Scenario: Cancel all worktrees
- **WHEN** the client receives `cancel --all`
- **THEN** it refuses until a Manager credential exists

#### Scenario: Wait on an ended job
- **WHEN** `wrq wait ID` finds that the job already ended
- **THEN** it checks log availability without fetching retained output and reports the outcome and exit code
- **AND** it reports `logs expired` for deliberate eviction, while unexpected file loss remains a host fault
- **AND** `wrq wait ID --replay` still replays the retained output before reporting the outcome and exit code
