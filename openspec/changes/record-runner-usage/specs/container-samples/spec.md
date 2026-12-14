## ADDED Requirements

### Requirement: Runner usage minutes

The coordinator SHALL record typed one-minute process and per-thread-group figures in the metric store, separately from job resource samples. It SHALL account for all measured process CPU and SHALL NOT acquire the coordinator state lock to collect or store these figures.

#### Scenario: A thread exits between samples

- **WHEN** a thread consumes CPU that was not captured on its name before it exits
- **THEN** the `exited` group contains the unassigned CPU time
- **AND** the group CPU times sum to the process CPU time for the minute

#### Scenario: A retention pass expires raw minutes

- **WHEN** the runner usage watermark advances past a minute outside both the job raw retention and the last 24 hours
- **THEN** the same transaction folds that minute into the hourly process and thread-group rollups for its build and removes the raw rows
- **AND** hourly rows remain until the rollup retention window expires

### Requirement: Route costs in runner usage

The coordinator SHALL record typed minute deltas from its existing HTTP route cost counter, keyed
by minute, static route template and status class. It SHALL NOT record raw request paths, or write
rows for classes with neither new requests nor new bytes.

#### Scenario: A stream finishes after its request minute

- **WHEN** the route counter reports new bytes but no new requests
- **THEN** the minute records the bytes with zero requests and zero latency bounds

#### Scenario: A route minute expires

- **WHEN** the watermark expires a minute with a route usage row
- **THEN** retention adds its counts, handler CPU and bytes to its hourly rollups before deleting it
- **AND** the rollup retains the maximum minute p50 and p99 bucket bounds
