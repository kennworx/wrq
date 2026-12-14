## ADDED Requirements

### Requirement: Calculate attempt figures

The coordinator SHALL calculate CPU mean, median, p90 and peak, memory peak, throttled time and frozen time from the raw samples of an attempt. Percentiles SHALL interpolate between ranks. Memory peak SHALL use the highest available cgroup peak, otherwise the highest sampled job memory. Throttled time SHALL sum each container's largest cumulative counter; frozen time SHALL be zero until overload freezing is implemented. With no samples there SHALL be no figures.

#### Scenario: A bursty attempt

- **WHEN** an attempt has nine samples using one CPU and one sample using eight CPUs
- **THEN** its mean SHALL be 1.7 CPUs and its peak SHALL be eight CPUs.

### Requirement: Sum active containers

At each sample timestamp the calculation SHALL sum each active container's latest reading, carrying it at most ten seconds; a final reading contributes at its timestamp and ends that container's contribution thereafter. A final reading and regular reading with the same container and timestamp SHALL count once.

#### Scenario: A sidecar ends early

- **WHEN** a sidecar's final sample has been included
- **THEN** its reading SHALL not contribute at any later timestamp.

### Requirement: Store settled figures

When an attempt ends and cleanup is confirmed, the coordinator SHALL retain its figures by job id and attempt in the metric store, independently of ledger retention. A container job's grouping key SHALL be project and job name, never branch; a CI attempt SHALL have no grouping key until #962 supplies workflow identity. Repeated observation SHALL not duplicate or replace figures.

#### Scenario: The coordinator restarts

- **WHEN** an attempt's figures were stored before a coordinator restart
- **THEN** the figures SHALL remain available after the restart.

### Requirement: Retain final marker

The metric store SHALL retain the final-sample marker independently of the final cumulative CPU counter. Existing samples without the marker SHALL read as not final.

#### Scenario: A final sample has no CPU counter

- **WHEN** a final sample lacks a cumulative CPU counter
- **THEN** its final marker SHALL still be retained.

#### Scenario: An attempt is stopped between samples

- **WHEN** the runner returns an ended attempt from any poll path
- **THEN** it SHALL make the last available container readings available before the coordinator computes figures.

#### Scenario: A running attempt is cancelled

- **WHEN** cancellation directly stops a running attempt and returns it ended
- **THEN** the runner SHALL make its last available container readings available before the coordinator computes figures.
