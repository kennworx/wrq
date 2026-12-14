## MODIFIED Requirements

### Requirement: Expand admitted TLA jobs
The runner SHALL use the admission's CPUs and memory as container limits and checker arguments, running `wrq exec` in an image with pinned engine identities. When the runner is configured with a supervisor binary, it SHALL copy that binary over the image's `wrq` before a TLA or Quint job starts, so the job runs the runner's own supervisor.

#### Scenario: Host size admission
- **WHEN** a TLA job is admitted
- **THEN** its container is pinned to the ledger's CPU ids and memory limit and the engine uses that CPU count and matching memory limit

#### Scenario: Explicit timeout override
- **WHEN** a configuration or job declares a timeout
- **THEN** that timeout replaces the size's default time cap, including a longer timeout

#### Scenario: Engine image with an older supervisor
- **WHEN** a Quint or TLA job starts from an engine image whose `wrq` predates the runner's
- **THEN** the job runs the runner's supervisor and records the same level rows while it runs as the runner's code does
