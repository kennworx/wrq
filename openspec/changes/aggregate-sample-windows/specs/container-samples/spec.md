## ADDED Requirements

### Requirement: Raw sample window totals

The metric store SHALL aggregate CPU-hours and memory GiB-hours by host over an inclusive time window, counting each raw sample as five seconds and each overlapping whole-minute rollup by its sample count. The aggregate SHALL use samples independently of the jobs retained in the ledger.

#### Scenario: An ended job has left the ledger

- **WHEN** its samples fall within the queried window
- **THEN** its sampled CPU and memory use SHALL contribute to its host's totals

#### Scenario: No sample falls within the window

- **WHEN** the window contains neither raw samples nor overlapping rollups
- **THEN** the store SHALL return no host totals
