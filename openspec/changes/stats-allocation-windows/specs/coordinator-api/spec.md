## ADDED Requirements

### Requirement: Stats metric windows
The Stats API SHALL obtain used CPU-hours and throttled seconds from metric-store window totals independently of ledger retention. It SHALL report the oldest retained sample and allocation timestamps, the first included sample per host, and SHALL group allocation records in the window by host and scope, reporting each group's first included timestamp. Each gauge SHALL report its mean and maximum; each cumulative counter SHALL report the difference between its last and first values, or its last value if it decreased. No allocation records SHALL produce no allocation figures.

#### Scenario: Samples outlive ledger jobs
- **WHEN** a Stats window contains samples for more jobs than the ledger retains
- **THEN** used CPU-hours SHALL include all retained samples in that window

#### Scenario: Allocation records start after a window
- **WHEN** a requested window begins before the oldest allocation record
- **THEN** the API SHALL report the oldest allocation timestamp so its covered span can be stated

#### Scenario: Hosts and pools begin at different times
- **WHEN** samples or allocation records for a host or pool begin after other hosts or pools
- **THEN** the API SHALL report their own covered start instead of implying the global start applies to them

#### Scenario: Allocation counter resets
- **WHEN** the last counter value in a window is less than its first
- **THEN** the API SHALL report the last value
