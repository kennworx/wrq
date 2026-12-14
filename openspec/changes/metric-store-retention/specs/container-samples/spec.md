## ADDED Requirements

### Requirement: Metric retention and rollups

The coordinator SHALL retain raw samples for 14 days and one-minute per-container CPU and memory rollups for 365 days by default, configurable in its host config. Each rollup SHALL carry the mean, maximum and count for both metrics. The store SHALL roll up complete UTC minutes before deleting their raw rows in the same transaction and SHALL use time indexes for pruning. Late samples SHALL be incorporated without replacing earlier readings.

#### Scenario: Retention is interrupted

- **WHEN** retention fails after writing rollups but before deleting the corresponding raw samples
- **THEN** neither the rollups nor the deletion SHALL be committed

#### Scenario: Query crossing the raw window

- **WHEN** a caller queries rollups for an older interval and raw samples for a newer interval
- **THEN** rollup reads SHALL return whole minutes overlapping the requested interval, identifying the minute start and its coarser resolution, and raw reads SHALL return only raw samples

#### Scenario: Retention commits between the two reads of a range

- **WHEN** a caller reads one container's raw samples and rollups of a range together and a retention pass commits while it reads
- **THEN** both results SHALL come from one snapshot, so each reading counts once, as its raw row or in a rollup, and none is lost
