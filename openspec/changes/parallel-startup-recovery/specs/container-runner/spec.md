## ADDED Requirements

### Requirement: Check running attempts concurrently at startup
The service SHALL check the saved attempts of running jobs against Docker concurrently during startup, up to the positive integer `recovery_parallelism` in host config (default eight). It SHALL preserve serial result order and existing settlement rules, including handling of failed inspections. It SHALL NOT admit jobs until recovery is complete.

#### Scenario: Checks finish out of order
- **WHEN** a check finishes before an earlier attempt's check
- **THEN** the checked count advances, but the results are passed to the ledger in the serial recovery order

#### Scenario: Status during recovery
- **WHEN** an operator calls `wrq status` during startup recovery
- **THEN** the recovering line reports checked and total running jobs, including checks that finished with a fault
