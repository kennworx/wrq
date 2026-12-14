## ADDED Requirements

### Requirement: Allocation record retention
The metric store SHALL delete allocation records older than the raw sample cutoff in the same transaction as sample retention.

#### Scenario: Allocation record is older than raw retention
- **WHEN** retention runs with an allocation record older than the raw cutoff
- **THEN** it SHALL delete that record even if it is within rollup retention
