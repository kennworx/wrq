## ADDED Requirements

### Requirement: Build an exact runner version as a container job

The candidate job SHALL build the requested commit of the configured repository and branch and use the same manifest layout as operator deploy. Its validated output SHALL remain beside `versions/` until publication.

#### Scenario: A build passes

- **WHEN** a build passes and its copied output has the expected manifest, executable and UI
- **THEN** completion records the candidate's commit, job ID, checksum, and ledger schema, writes `failed` with `staged: not yet applied` inside the candidate, and moves the whole directory into `versions/<version>/` in one rename
- **AND** the application outcome remains `never applied` and both startup and reload skip it until explicit apply

#### Scenario: Completion is replayed after an interrupted publication

- **WHEN** completion is retried for the same ended job after reopening the coordinator's store
- **THEN** it publishes the retained candidate or returns the matching already-published record without overwriting another version

#### Scenario: A build fails

- **WHEN** the job fails or its copied output is incomplete
- **THEN** the record identifies the failed job and the reason, and no complete candidate is collected

### Requirement: Submit trusted builds with isolated source acquisition

The combined coordinator SHALL prepare runner version builds off its main loop and SHALL NOT accept their reserved job IDs from ordinary submissions. Each build SHALL be queued locally with declared CPU and memory capped by `[build]`, without an attempt timer or foreground lease.

#### Scenario: An isolated fetch succeeds

- **WHEN** the exact requested commit is verified on the configured HTTPS branch
- **THEN** only its source archive is supplied to the build, with no Git metadata
- **AND** only the fetch uses the dedicated repository-scoped read-only Git credential from the host's `[update].fetch_token_file`; it does not pass it to the build, its declaration, arguments or logs

#### Scenario: The Git credential is missing or empty

- **WHEN** the host has no configured credential file, the file is missing, or it is empty
- **THEN** the build request fails with a reason identifying the cause without submitting a job

#### Scenario: The source fetch fails

- **WHEN** Git fails or the commit cannot be verified
- **THEN** the failure is recorded without Git diagnostics or credentials, no build is submitted, and the pending request can advance

### Requirement: Coalesce and reconcile runner version builds

The coordinator SHALL persist at most one active request and one pending replacement in its store. The builder interface SHALL find or submit the active job under a stable identity; it SHALL NOT submit another job for that identity on replay.

#### Scenario: A new request arrives during a build

- **WHEN** the requested commit is already active, pending, or published as a complete version
- **THEN** the existing identity is returned
- **AND** a distinct request received during a build replaces the pending request without starting it

#### Scenario: The coordinator restarts during a build

- **WHEN** the active job has not ended
- **THEN** reconciliation preserves the active request and its candidate and does not start the pending request
- **AND** after a terminal outcome, reconciliation records the outcome or artifact failure and promotes the durable pending request
- **AND** candidate directories in the internal build namespace without an active request are removed without touching published versions

#### Scenario: Publication cannot replace an occupied target

- **WHEN** the target belongs to another build or no longer matches its record
- **THEN** reconciliation preserves the target and its history, records a terminal conflict by job ID, and promotes the pending request in the same SQLite transaction
- **AND** a retryable I/O error leaves the request active instead

### Requirement: Keep durable version records

The coordinator SHALL retain the latest 200 version records and SHALL NOT remove version directories as part of history retention.

#### Scenario: First startup and subsequent restart

- **WHEN** the ledger first opens with the new history and versions are already present
- **THEN** it records those versions with unknown commits, and reopening the ledger does not import them again
