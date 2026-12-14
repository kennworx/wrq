## ADDED Requirements

### Requirement: Private generated client list

When the private listener is enabled, the coordinator SHALL serve the generated `clientLs` operation using the existing HTTP job list implementation. It SHALL run list reads and serialization off the executor, bound their concurrency without waiting for a permit, and preserve execution capacity for ordinary published reads even when replay reads, wait projections and list work are all at their limits.

#### Scenario: A client lists jobs on either listener

- **WHEN** a client lists, filters, pages or looks up jobs against the same publication and stored rows
- **THEN** completed responses preserve list order, cursors, keyed replies, wire shape and size caps on both listeners, aside from time-varying fields
- **AND** malformed requests preserve the legacy validation order and faults.

#### Scenario: List read capacity is full

- **WHEN** the private list has no available permit
- **THEN** it refuses another list read with 503 without enqueuing it
- **AND** ordinary published reads retain their own admission and execution capacity.

#### Scenario: A private list request is slow

- **WHEN** a request for `clientLs` passes the existing body cap within the two-second request deadline and takes a list permit
- **THEN** a fresh seven-second connection deadline covers the read, encoding and send, without renewing on progress
- **AND** expiry closes that connection, but the blocking work holds its permit until it finishes
- **AND** the legacy listener and other private operations retain their existing deadlines.
