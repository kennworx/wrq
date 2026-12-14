## ADDED Requirements

### Requirement: Per-container samples

The runner SHALL record samples every five seconds for each readable main service, sidecar and labelled `ci-task` container. Each sample SHALL identify the container and carry `container.cpu.usage`, `container.memory.usage` and `container.cpu.throttled_time`, plus `memory.peak` when available, with attributes `wrq.job.id`, `wrq.job.name`, `wrq.source.project`, job kind, `wrq.host` and `wrq.service`.

#### Scenario: A job has multiple containers

- **WHEN** a job's main service and sidecar have readable cgroup values at a sampling time
- **THEN** the metric store SHALL retain separate samples for both container identities

#### Scenario: The kernel does not provide memory.peak

- **WHEN** a container's `memory.peak` cannot be read
- **THEN** its sample SHALL mark the peak unknown rather than zero

### Requirement: Sample storage

The coordinator SHALL keep samples behind a `SampleStore` interface in a SQLite file separate from its ledger. The store SHALL accept batched writes and query a time range per container, using container id and job id as durable identity. Rollups and pruning are a separate retention step.

#### Scenario: A batch is stored and the coordinator restarts

- **WHEN** a batch is written and the store is reopened
- **THEN** a range query SHALL return its stored samples under their original container identities

### Requirement: Last observed cumulative CPU

An attempt SHALL keep its last successful one-second cumulative CPU reading per container as its final cumulative CPU. A missing reading SHALL remain unknown; the runner SHALL NOT substitute zero or claim an exact exit total.

#### Scenario: A short run ends between five-second samples

- **WHEN** a two-second container has a successful one-second CPU reading before it exits
- **THEN** its final cumulative CPU SHALL be that last successful reading

#### Scenario: No CPU reading succeeds

- **WHEN** no cumulative CPU reading is available for a container
- **THEN** its final cumulative CPU SHALL be unknown

### Requirement: Sample delivery

The runner SHALL keep an attempt's samples until the coordinator observes that attempt, and SHALL hand them over only in the reply to that observation. The coordinator SHALL write them to the metric store and SHALL NOT keep them in its saved state. An attempt SHALL keep at most 2048 waiting samples, dropping the oldest first.

#### Scenario: The runner polls an attempt on its own

- **WHEN** the runner's own timeout loop or maintenance polls an attempt with waiting samples
- **THEN** those samples SHALL stay waiting for the coordinator's next observation

#### Scenario: The coordinator observes an attempt

- **WHEN** the coordinator observes an attempt whose reply carries samples
- **THEN** the samples SHALL be in the metric store and not in the job's stored attempt
