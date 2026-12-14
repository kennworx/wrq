## ADDED Requirements

### Requirement: Local CPU readings during a slow coordinator tick
Job list and detail views SHALL use a newer CPU reading from the local sampler for the running attempt in the last queue snapshot. A live reading SHALL NOT change the published lifecycle state.

#### Scenario: Queue publication is held
- **WHEN** the coordinator has not published a new snapshot and the sampler reads a listed local attempt again
- **THEN** the page uses that measurement and its actual timestamp without waiting for the tick
