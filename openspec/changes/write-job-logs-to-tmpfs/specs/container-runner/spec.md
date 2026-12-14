## ADDED Requirements

### Requirement: Keep engine job logs on bounded tmpfs

With the host log directory mounted, the runner SHALL override logging for every service with `k8s-file`, a separate `<job id>-<service>.log` path under `<logs.dir>/<runner id>/<job id>/`, and a 64 MiB cap per service. `logs.dir` SHALL be absolute and default to `/dev/shm/wrq` when absent. Log collection SHALL continue through the engine logs API. With no log directory mounted, the runner SHALL use `json-file`.

#### Scenario: A job with a sidecar ends
- **WHEN** a job with a sidecar runs with the host log directory mounted
- **THEN** each service has its own capped log file
- **AND** when the job finishes or is cancelled, teardown removes the files after collecting output and removing the containers

#### Scenario: The runner restarts with abandoned logs
- **WHEN** maintenance finds log directories owned by this runner
- **THEN** it removes abandoned directories and leaves the logs of active jobs and other runners intact

#### Scenario: The engine replaces its log file at the cap
- **WHEN** the engine replaces a log file after the runner captured output from its previous generation
- **THEN** the runner keeps the retained records and reads both streams of the new generation from the beginning
- **AND** it does not combine streams across a replacement during capture, and reports that unread output may have been lost

#### Scenario: Another job would exhaust the host's log reserve
- **WHEN** the prospective and held service caps together exceed `[memory] reserve`
- **THEN** the job waits with a reason that names the log charge
- **AND** the host view shows the reserve charge, which includes frozen jobs until attempt cleanup
- **AND** the job cannot block later jobs on a host whose entire reserve is smaller than its charge

#### Scenario: Restore a snapshot that predates engine log reservations
- **WHEN** a saved job has no engine log charge
- **THEN** the coordinator recovers the service count from the saved project, including undeclared dependencies
- **AND** when that count is unknown, the job cannot start and any existing admission holds the full reserve

#### Scenario: Engine files are measured at teardown
- **WHEN** a job's tmpfs engine logs still exist before cleanup
- **THEN** their combined size is recorded before removal and shown on the job
- **AND** the measurement remains absent for attempts without tmpfs files, including empty prepared directories
- **AND** a sampling failure leaves a diagnostic and does not prevent cleanup

#### Scenario: The engine rejects the logging setup
- **WHEN** the engine refuses the driver or a logging option during create
- **THEN** the runner reports the fallback once, removes any partially created containers of the job, and uses `json-file` for the retry and further jobs until restart
