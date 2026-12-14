## MODIFIED Requirements
### Requirement: Commands and scope
The client SHALL implement run, submit, wait, status, ls, cancel and tla resume. Status and ls SHALL
support readable text and --json. Default scope SHALL be the current worktree; --all SHALL remove
it. Cancel without an id SHALL select the latest job in scope, and an explicit id SHALL address any
job. Run SHALL submit and wait; wait SHALL replay retained stdout and stderr from the beginning.
TLA resume SHALL accept an id and optional --size, --timeout and --memory overrides.

#### Scenario: Address a job
- **WHEN** cancel receives an explicit id
- **THEN** it cancels that job regardless of the client's worktree

### Requirement: Outcome codes
Container exit codes SHALL pass through; oom/timeout/cancelled/error SHALL use 137/124/130/70,
paused TLA jobs 75, and usage/connection faults 64/69. Every outcome SHALL have an explicit stderr
explanation. A cap-pause report SHALL include the cap, queue probe and resume command. TLA OOM
SHALL suggest the next size, using resume when a checkpoint exists and submit otherwise. At big,
cap pauses SHALL advise a longer timeout and OOM SHALL advise a higher memory override.

#### Scenario: Already at big
- **WHEN** a big TLA job pauses at its cap or ends OOM
- **THEN** the report advises increasing timeout or memory respectively, instead of repeating --size big

#### Scenario: Memory limit
- **WHEN** a container job ends oom
- **THEN** run and wait exit 137 and advise resubmitting with a higher memory limit

### Requirement: Versioned coordinator verbs
Each JSON request SHALL carry a protocol version and travel through docker --context HOST exec
-i wrq-runner wrq vm VERB. Incompatible versions SHALL be refused with the side and version to
update. A single coordinator SHALL commit queue, ledger, source and results through a storage
trait, SQLite by default, with a shared conformance suite for implementations. Protocol 3 SHALL
carry the Paused TLA state and outcome. Responses to protocol-2 clients SHALL retain version 2
and encode that outcome as Failed(75) with Ended, preserving the previous wire representation.

#### Scenario: Recover admission
- **WHEN** the coordinator restarts after committing admission
- **THEN** it observes the existing attempt without executing a second attempt

#### Scenario: Previous-version client
- **WHEN** a protocol-2 client reads a TLA job paused at its cap
- **THEN** the response uses version 2, Ended and Failed(75), while protocol-3 clients receive Paused
