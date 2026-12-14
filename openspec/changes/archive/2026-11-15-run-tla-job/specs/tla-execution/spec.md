## ADDED Requirements

### Requirement: Expand admitted TLA jobs
The runner SHALL use the admission's CPUs and memory as container limits and checker arguments, running `wrq exec` in an image with pinned engine identities.

#### Scenario: Host size admission
- **WHEN** a TLA job is admitted
- **THEN** its container is pinned to the ledger's CPU ids and memory limit and the engine uses that CPU count and matching memory limit

#### Scenario: Explicit timeout override
- **WHEN** a configuration or job declares a timeout
- **THEN** that timeout replaces the size's default time cap, including a longer timeout

### Requirement: Supervise and settle TLA engines
The supervisor SHALL enforce the running time cap and atomically record exit status, counters, checkpoint and memory facts in a generic envelope with a TLA payload. The runner SHALL settle those facts idempotently against the expected result.

#### Scenario: Expected results
- **WHEN** a model passes a must-pass configuration or fails the named property of a must-fail configuration
- **THEN** the outcome is passed

#### Scenario: Unexpected result
- **WHEN** the checker completes with a different result than expected
- **THEN** the outcome is unexpected result

#### Scenario: Container memory kill
- **WHEN** the container runtime or retained kernel evidence reports a memory kill
- **THEN** the outcome is oom even when supervisor facts are absent
