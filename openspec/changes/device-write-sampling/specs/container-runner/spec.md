## ADDED Requirements

### Requirement: Live attempt writes

The runner SHALL publish the sampled attempt's accumulated cgroup writes in its live usage, unknown until a readable sample. On settlement the final recorded job total replaces the live attempt value.

#### Scenario: The cgroup counter grows

- **WHEN** successive readable samples show 0, 50 MiB and 100 MiB written
- **THEN** live usage SHALL follow those totals and the settled attempt SHALL record 100 MiB

#### Scenario: A real container writes 100 MiB

- **WHEN** a real-engine container writes and fsyncs 100 MiB
- **THEN** its final cgroup counter SHALL be within 10% of 100 MiB (90–110 MiB)

### Requirement: Hourly device writes

The runner SHALL sample the configured Linux block device's sectors-written counter at most hourly, converting sectors to 512 bytes, and SHALL retain the last 48 samples in memory. It SHALL persist UTC-day totals and the latest counter so a restart preserves the day's total. Each delta SHALL belong to the day of its later sample. A decreased counter SHALL establish a new baseline. An unreadable counter SHALL leave the recorded total unchanged and be logged once until recovery.

#### Scenario: A write database fails during maintenance

- **WHEN** a sample cannot be saved
- **THEN** the runner SHALL log the failure and continue maintenance

#### Scenario: Normal sampling jitter moves the 24-hour boundary

- **WHEN** the closest sample to 24 hours before the latest sample is at most 45 minutes away and there are no two-hour gaps
- **THEN** the getter SHALL sum complete deltas between those samples and report the actual span with an approximate flag, without interpolation

#### Scenario: Today's sample becomes stale

- **WHEN** the latest successful device sample reaches two hours old
- **THEN** the current-day getter SHALL report unknown until a fresh sample succeeds

#### Scenario: A 24-hour window is incomplete

- **WHEN** no boundary sample is within 45 minutes, a relevant gap reaches two hours, or the latest sample is stale
- **THEN** the 24-hour getter SHALL report unknown

#### Scenario: A counter increases across the UTC day boundary

- **WHEN** a successful sample on a new UTC day exceeds the preceding sample
- **THEN** the difference SHALL be recorded in the new day's total

#### Scenario: A counter resets

- **WHEN** a successful counter is lower than its preceding sample
- **THEN** the runner SHALL add no bytes for that interval and use the lower counter as the new baseline
