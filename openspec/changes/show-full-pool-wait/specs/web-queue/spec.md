## ADDED Requirements

### Requirement: Complete shared pool waiting reasons

The API SHALL carry the server's complete waiting explanation, including the declared CPU demand and the best eligible pool's measured room for a shared CPU wait under load. `wrq ls` SHALL print it without repeating the same reason, and the Queue page SHALL expose it in the expandable row detail. `wrq queue status` SHALL also print the queue head's host-specific explanation when present. The queue-status field SHALL be optional for compatibility.

#### Scenario: A waiting head reports the best pool's room

- **WHEN** the 8-CPU head cannot start and the best eligible pool is tests with 7.8 CPUs of actual room
- **THEN** the explanation includes `needs 8, best pool has 7.8 CPUs (tests pool)` without repeating the room calculation
