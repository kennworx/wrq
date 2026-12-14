## ADDED Requirements
### Requirement: Pause kinds in stats and run history
The outcomes counted by `GET /api/stats` and listed by the run history SHALL tell a pause from a stop at the cap: a run paused with the kind `cap` SHALL count and filter as `at_cap`, and a run paused with any other kind as `paused`. The job record's `outcome` SHALL stay `paused` for both, with the kind in `pause`. The Stats page SHALL show a column "At cap" beside "Pause" and offer `at_cap` as an outcome filter, and its verdict "stops at its time cap in every run" SHALL rest on the `at_cap` count.

#### Scenario: Two counts
- **WHEN** a job name ended once paused by the owner and twice stopped at its cap
- **THEN** its stats row has `outcomes` `{"paused":1,"at_cap":2}`, and `outcome=at_cap` leaves the two cap stops
