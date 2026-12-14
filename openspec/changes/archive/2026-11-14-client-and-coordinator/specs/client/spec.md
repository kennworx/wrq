# client Specification

## Purpose
Submit and observe container jobs through the durable coordinator, preserving source scope,
output streams, outcomes and foreground ownership across interruptions and restarts.

## ADDED Requirements

### Requirement: Submit project sources
The client SHALL find .wrq.toml through the nearest parent up to the git root, support -f and
command arguments after --, and record repository name, worktree and optional WRQ_AGENT. It SHALL
archive git tracked and nonignored untracked files, then apply Docker ignore rules including
negation and recursive globs. The host SHALL enforce archive size and extraction boundaries.

#### Scenario: Submit twice deliberately
- **WHEN** two submissions have identical inputs
- **THEN** they have different job ids and share the stored content archive

### Requirement: Commands and scope
The client SHALL implement run, submit, wait, status, ls and cancel. Status and ls SHALL support
readable text and --json. Default scope SHALL be the current worktree; --all SHALL remove it.
Cancel without an id SHALL select the latest job in scope, and an explicit id SHALL address any
job. Run SHALL submit and wait; wait SHALL replay retained stdout and stderr from the beginning.

#### Scenario: Address a job
- **WHEN** cancel receives an explicit id
- **THEN** it cancels that job regardless of the client's worktree

### Requirement: Outcome codes
Container exit codes SHALL pass through; oom/timeout/cancelled/error SHALL use 137/124/130/70,
usage/connection faults 64/69. Every outcome SHALL have an explicit stderr explanation.

#### Scenario: Memory limit
- **WHEN** a job ends oom
- **THEN** run and wait exit 137 and advise resubmitting with a higher memory limit

### Requirement: Connection recovery
Clients SHALL retry a lost connection for the configured grace period and resume logs after the
last printed record.

#### Scenario: Reconnect a foreground client
- **WHEN** the coordinator connection is lost
- **THEN** the client reports reconnecting and retries for its configured grace period
- **AND** resumes after the last emitted log record without duplicates

### Requirement: Foreground ownership
Run SHALL renew a durable lease; an expired lease SHALL cancel its job. Interrupting run SHALL
cancel it; interrupting wait SHALL never cancel it. Progress SHALL be printed on stderr with a
wrq: prefix once per configured interval (default one minute).

#### Scenario: Restart the coordinator
- **WHEN** a run client reconnects before its two minute default grace expires
- **THEN** its lease is renewed and the job continues

### Requirement: Versioned coordinator verbs
Each JSON request SHALL carry a protocol version and travel through docker --context HOST exec
-i wrq-runner wrq vm VERB. Incompatible versions SHALL be refused with the side and version to
update. A single coordinator SHALL commit queue, ledger, source and results through a storage
trait, SQLite by default, with a shared conformance suite for implementations.

#### Scenario: Recover admission
- **WHEN** the coordinator restarts after committing admission
- **THEN** it observes the existing attempt without executing a second attempt
