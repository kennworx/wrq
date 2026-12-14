# client Specification

## Purpose
Submit and observe container jobs through the durable coordinator, preserving source scope,
output streams, outcomes and foreground ownership across interruptions and restarts.
## Requirements
### Requirement: Submit project sources
The client SHALL find .wrq.toml through the nearest parent up to the git root, support -f and
record repository name, worktree, the worktree's git branch (the short commit when HEAD is
detached, none when git cannot say) and optional WRQ_AGENT.

#### Scenario: Submit twice deliberately
- **WHEN** two container submissions have identical inputs
- **THEN** they have different job ids and share the stored content archive

For container jobs it SHALL append command arguments after -- and archive git tracked and
nonignored untracked files, then apply Docker ignore rules including negation and recursive globs.
For TLA jobs it SHALL package only model inputs with deterministic metadata, submit each
configuration with its content id, and accept --size. The host SHALL enforce archive size and
extraction boundaries.

#### Scenario: Submit identical model inputs
- **WHEN** two TLA submissions have identical inputs, checking options and engine identity
- **THEN** they have the same content id

### Requirement: Commands and scope
The client SHALL implement run, submit, wait, status, ls, cancel and tla resume. Status and ls SHALL
support readable text and --json. Status and ls default to the current worktree; --all removes
that scope. Cancel without an id SHALL select the latest job in the caller's worktree; cancel --all
SHALL be refused. Cancel, priority, pause and resume SHALL refuse another worktree's job with
`job <id> belongs to worktree <worktree>`. A request without a worktree SHALL be treated as the
owner/Manager class for now. Run SHALL submit and wait; wait SHALL replay retained stdout and stderr from the beginning.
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

### Requirement: Connection recovery
Clients SHALL retry a lost connection for the configured grace period and resume logs after the
last printed record.

#### Scenario: Reconnect a foreground client
- **WHEN** the coordinator connection is lost
- **THEN** the client reports reconnecting and retries for its configured grace period
- **AND** resumes after the last emitted log record without duplicates

#### Scenario: HTTP success with an incompatible response body
- **WHEN** the coordinator answers successfully over HTTP but its response body cannot be decoded
- **THEN** the client stops without reconnecting and reports the decode error
- **AND** it suggests checking the runner version with `wrq version --runner` and updating the client with `just install`

#### Scenario: HTTP route temporarily unavailable
- **WHEN** foreground lease renewal or log replay gets an HTTP 404 without a coordinator refusal
- **THEN** the client retries within its reconnect window rather than treating the job as missing
- **AND** if the route stays unavailable, it returns exit code 69 when the window runs out

### Requirement: Foreground ownership
Run SHALL renew a foreground lease whose identity is durable and whose deadline is kept in memory;
renewals SHALL not save the ledger. Snapshots SHALL publish the current deadline. The coordinator
SHALL retain the client's declared minimum lease window and use the larger of it and its configured
lease grace. The coordinator SHALL refuse a client-declared window longer than 3,600 seconds or a
window on a submission without a foreground lease. A client without a declared window uses the
configured grace. An expired lease SHALL
cancel its job and record a note explaining the expiry. A wait that renews a lease
SHALL carry the caller's worktree and SHALL refuse another worktree's job with `job <id> belongs to
worktree <worktree>` and exit code 64. A wait without a lease remains an open read. A request without
a worktree is treated as the owner/Manager class for now. Acquiring a foreground lease on an existing
live job SHALL apply the same worktree check before changing the job or its references. Interrupting run SHALL
cancel it; interrupting wait SHALL never cancel it. Progress SHALL be printed on stderr with a
wrq: prefix once per configured interval (default one minute). The host SHALL refuse run for TLA
and Quint by default and direct the caller to submit and wait; host config MAY disable refusal.

#### Scenario: Foreground wait fails
- **WHEN** a run's wait ends with an error after submitting its job
- **THEN** it makes one bounded cancellation attempt for that job and returns the original error
- **AND** reports a failed cancellation and the foreground lease expiry on stderr
- **AND** a plain wait never cancels the job

#### Scenario: Renew another worktree's lease
- **WHEN** a wait with a lease names a job of another worktree
- **THEN** the coordinator refuses it without renewing the lease
- **AND** a wait without a lease can still read that job

#### Scenario: Restart the coordinator
- **WHEN** the coordinator restarts with a live foreground lease
- **THEN** it grants a fresh lease window and publishes that deadline in snapshots
- **AND** a client that reconnects within that window renews the lease and the job continues

#### Scenario: Foreground model checking
- **WHEN** run selects a TLA job and host policy uses the default refusal
- **THEN** it refuses with advice to use submit and wait

### Requirement: Versioned coordinator verbs
Each JSON request SHALL carry a protocol version and travel through docker --context HOST exec
-i wrq-runner wrq vm VERB.

#### Scenario: Recover admission
- **WHEN** the coordinator restarts after committing admission
- **THEN** it observes the existing attempt without executing a second attempt

Incompatible versions SHALL be refused with the side and version to update. A single coordinator
SHALL commit queue, ledger, source and results through a storage trait, SQLite by default, with a
shared conformance suite for implementations. Protocol 4 SHALL carry sequenced level facts and
accept protocol 3 for one release. Protocol 2 SHALL be refused with an update diagnostic.

#### Scenario: Previous supported client
- **WHEN** a protocol-3 client reads a TLA job paused at its cap
- **THEN** the response carries Paused

#### Scenario: Unsupported protocol
- **WHEN** a protocol-2 client sends a coordinator request
- **THEN** the coordinator refuses it with an update diagnostic

### Requirement: Archive link boundary
Archive validation SHALL resolve symlink chains against the complete job tree, including forward
references, before publishing or reusing a tree. It SHALL refuse escape and cycles, preserve safe
internal/dangling links, and prevent extraction through symlink parents.

#### Scenario: A link redirects a parent component
- **WHEN** a points to . and b points to a/../outside
- **THEN** submission is refused regardless of entry order or leading ./ paths

### Requirement: Retained results outlive logs
Age and disk-floor log eviction SHALL preserve the durable outcome returned by wait. Wait SHALL
report that logs expired. Unexpected file loss SHALL remain a host fault.

#### Scenario: Wait after deliberate eviction
- **WHEN** a job with exit code 23 has its attempt evicted under normal retention
- **THEN** a fresh wait exits 23 with a log-expiration notice, including after a restart

#### Scenario: Eviction precedes outcome observation
- **WHEN** startup recovers and evicts a completed attempt before its outcome reaches SQLite
- **THEN** its synced expiration record restores the final outcome to the coordinator

### Requirement: Reconnect omission notices
A resumed wait SHALL report newly omitted intervals after its cursor. Its next cursor SHALL
acknowledge those gaps so unchanged output does not repeat warnings.

#### Scenario: Unseen output was evicted
- **WHEN** the client printed sequence 1 and retention leaves only sequences 1 and 3
- **THEN** reconnecting after 1 reports the gap and returns sequence 3
- **AND** reconnecting after the returned cursor reports no repeated warning

### Requirement: Raw job declarations remain private
Public job records returned by coordinator verbs SHALL replace the raw `job_file` with an empty
string. Internal durable records SHALL retain the original declaration for execution and recovery.
Job and Submission debug output, including containing Request, Response and State records, SHALL
omit raw declarations and their environment values.

#### Scenario: Status and list with a secret environment
- **WHEN** a submitted job file contains a secret in an env table
- **THEN** status/list JSON and debug output do not include that value or the raw declaration
- **AND** reopening durable coordinator state preserves the full declaration and value
