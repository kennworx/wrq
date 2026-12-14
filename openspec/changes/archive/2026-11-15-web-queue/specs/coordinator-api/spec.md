## ADDED Requirements

### Requirement: Stream-filtered log windows
The coordinator SHALL serve bounded windows and tail batches filtered by stream, with indexes and totals in the filtered view.

#### Scenario: Inspect stderr
- **WHEN** a client requests a window filtered to stderr
- **THEN** its total and indexes count stderr records and any retention markers
- **AND** the response retains each record's durable sequence
