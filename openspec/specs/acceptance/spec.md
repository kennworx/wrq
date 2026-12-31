# acceptance Specification

## Purpose
Provide repeatable local Docker evidence for walking-skeleton acceptance checks
1 to 3 and operator preparation for the manual runner deployment on #33.

## Requirements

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

### Requirement: Runner operator preparation
The repository SHALL contain a parseable host config example using #25's CPU
lists and sizes, and notes for rootless Podman startup and interpreting current
status output. Deployment recipes and the runner image are specified separately.

#### Scenario: Read the example
- **WHEN** the host-layout test parses the example host config
- **THEN** it confirms TLA ids 16–31, general ids 0–11 and the default sizes

### Requirement: Evidence-aware runner memory-kill check
The runner's memory-exhaustion integration check SHALL probe access to a live
container's cgroup v2 memory.events. It SHALL require oom when that source is
readable, Docker reports OOMKilled, or positive kernel evidence was retained. Otherwise
it SHALL permit oom or failed(137), print the missing source, and retain evidence-source and Docker-state
diagnostics. This test allowance SHALL NOT change production outcome rules.

#### Scenario: Kernel source is unavailable
- **WHEN** the known memory-exhaustion fixture has no readable cgroups, retained evidence or Docker OOM flag
- **THEN** its check accepts only oom or failed(137) and prints the missing source

#### Scenario: Kernel source is available
- **WHEN** the probe can read memory.events, Docker reports OOMKilled, or positive evidence was retained
- **THEN** the memory-exhaustion check requires oom

#### Scenario: Explicit exit 137
- **WHEN** a container explicitly exits 137 without OOM evidence
- **THEN** its existing integration check still requires failed(137)
