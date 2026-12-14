## ADDED Requirements

### Requirement: Job resource figures

The job detail endpoint SHALL expose settled figures per attempt, an aggregate over its attempts' raw samples including a running attempt, and the median CPU p90 and maximum memory peak of the last ten eligible figures of its container grouping key. Rollups SHALL NOT contribute to the aggregate. The summary SHALL be null when the key has no eligible figures or is not available. The endpoint SHALL identify attempts with unknown time bounds or no raw samples, and attempts whose first raw reading is later than the start, with coverage `complete`, `partial`, or `unknown`; it SHALL NOT attribute missing samples to expiration. When the metric store cannot be read, the endpoint SHALL still return the job and mark resource figures unavailable rather than reporting missing coverage.

#### Scenario: Running attempt

- **WHEN** a running attempt has samples
- **THEN** the job detail includes those samples in the aggregate and reports their coverage.

#### Scenario: Missing attempt readings

- **WHEN** one of the job's attempts has no usable time bounds or raw samples
- **THEN** its number is listed as missing, and coverage is partial if another attempt has readings or unknown otherwise.

#### Scenario: Partially retained readings

- **WHEN** an attempt has raw readings but its first reading is later than its start
- **THEN** the endpoint lists the attempt as partial and calculates the aggregate from its retained raw readings.

#### Scenario: Metric store fault

- **WHEN** the metric store cannot be opened or queried
- **THEN** the job detail remains available and marks its resource figures unavailable.
