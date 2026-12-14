## MODIFIED Requirements

### Requirement: Commands and scope
The client SHALL implement run, submit, wait, status, ls, cancel and tla resume. Status and ls SHALL
support readable text and --json. Default scope SHALL be the current worktree; --all SHALL remove
it. Cancel without an id SHALL select the latest job in scope, and an explicit id SHALL address any
job. Run SHALL submit and wait; wait SHALL replay retained stdout and stderr from the beginning,
except the lines of a sidecar, which it leaves out unless `--sidecars` is given.
TLA resume SHALL accept an id and optional --size, --timeout and --memory overrides.

#### Scenario: Address a job
- **WHEN** cancel receives an explicit id
- **THEN** it cancels that job regardless of the client's worktree

## ADDED Requirements

### Requirement: Replay of a job with sidecars

For a job that starts sidecars, `wrq wait` and `wrq run` SHALL replay only the lines of the service
that runs the job's command, each on the stream it came on, and SHALL print the sidecars' lines too
only with `--sidecars`. A job without sidecars SHALL replay as before.

#### Scenario: Test output without the database's log
- **WHEN** a job with a `db` sidecar ends and a client waits for it
- **THEN** the job's stdout lines are on stdout and its stderr lines on stderr
- **AND** the `db` lines are not printed unless `--sidecars` is given
