## ADDED Requirements

### Requirement: Aggregate attempt samples

The coordinator SHALL calculate CPU and sampled memory mean, median, p90 and peak over the aligned raw readings of requested attempts and inclusive time ranges, including a running attempt. Percentiles SHALL interpolate between ranks. Alignment SHALL follow the active-container rule for run figures, including final markers. The calculation SHALL use readings before the requested range only to seed alignment, at most ten seconds before the range and no earlier than the attempt start. It SHALL NOT emit pre-range readings as aggregate observations.

#### Scenario: An active sidecar precedes the range

- **WHEN** a sidecar reads 2 CPUs and 50 bytes at 1000 ms and the main container reads 5 CPUs and 200 bytes at 6000 ms, and the requested range is 6000 ms alone
- **THEN** the aggregate observation SHALL be 7 CPUs and 250 bytes.

#### Scenario: A sidecar ended before the range

- **WHEN** a sidecar's final reading precedes the requested range
- **THEN** it SHALL NOT contribute to readings in the range.

#### Scenario: A previous attempt precedes the range

- **WHEN** a reading precedes the current attempt's start
- **THEN** it SHALL NOT seed the current attempt's aggregate.

### Requirement: Report missing raw samples

The aggregate SHALL identify each requested attempt with no raw samples inside its requested range. If no requested attempt has samples in its range the figures SHALL be absent. Missing samples SHALL NOT be attributed to expiration.

#### Scenario: One attempt lacks readings

- **WHEN** one of two requested attempts has no raw samples in its range
- **THEN** the aggregate SHALL name that attempt as missing and calculate figures from the other attempt.

### Requirement: Summarize recent figures

The coordinator SHALL summarize the newest N eligible figures for a grouping key as the median CPU p90 and maximum memory peak, using the metric store's last-figures query. If there are no eligible figures, the summary SHALL be absent.

#### Scenario: Recent eligible attempts

- **WHEN** the newest two eligible attempts have CPU p90 values of 2 and 8 and memory peaks of 100 and 500 bytes
- **THEN** the summary SHALL report CPU 5 and memory 500 bytes.
