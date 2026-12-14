## ADDED Requirements

### Requirement: HTTP status while a local tick is held
HTTP status SHALL bound its wait for a local coordinator status reply when a queue snapshot is available and overlay current local CPU measurements when newer.

#### Scenario: The tick misses the status deadline
- **WHEN** an HTTP status request outlasts its wait for the tick
- **THEN** the response uses the last queue snapshot with newer sampler readings for its running local attempts
