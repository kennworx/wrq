## ADDED Requirements

### Requirement: Named local Docker acceptance groups
The workspace gate SHALL run named local Docker test groups for walking-skeleton
acceptance checks 1 to 3. The groups SHALL inspect concurrent jobs and sidecars
against their declared CPU/memory limits, check all outcomes and exit codes with
labelled cleanup, and exercise priority, FIFO, skip-ahead, lending and memory fit
with short container attempts admitted by the production ledger.

#### Scenario: Inspect concurrent attempts
- **WHEN** multiple admitted jobs, including a sidecar, are held alive
- **THEN** Docker inspection confirms their declared limits and disjoint CPU ids
- **AND** admission waits when CPU or usable memory capacity is exhausted

#### Scenario: Observe interrupt cleanup
- **WHEN** a running foreground client receives SIGINT
- **THEN** it exits 130 and requests cancellation
- **AND** a fresh wait observes cancelled/130 with no labelled containers, networks or per-run volumes remaining

#### Scenario: Exercise the queue
- **WHEN** many short jobs wait behind a job holding the host's CPUs
- **THEN** their admissions follow priority and FIFO
- **AND** further short attempts verify skip-ahead, lending and memory blockage

### Requirement: pve operator preparation
The repository SHALL contain a parseable pve host config example using #25's CPU
lists and sizes, and notes for rootless Podman startup and interpreting current
status output. The notes SHALL leave deployment and acceptance check 4 to #33.

#### Scenario: Read the example
- **WHEN** the pve-layout test parses the example host config
- **THEN** it confirms TLA ids 16–31, general ids 0–11 and the default sizes
