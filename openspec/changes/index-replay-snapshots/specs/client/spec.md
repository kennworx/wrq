## ADDED Requirements

### Requirement: Reuse the published job and retained-log index for replay

An in-progress continuation of the current attempt SHALL use the published job view without requesting a coordinator state snapshot. For a supported immutable retained log that has already been indexed, replay SHALL seek to the cursor instead of parsing earlier records again. A newly published file, missing or expired log, or changed attempt SHALL not reuse stale output. Replay responses for existing clients SHALL stay compatible.

#### Scenario: An unchanged cursor follows the last record

- **WHEN** a client repeats a continuation cursor at the end of an indexed retained log for the same running attempt
- **THEN** replay returns no new record without rescanning the log or asking the coordinator loop

#### Scenario: A later log snapshot adds output

- **WHEN** the runner replaces the attempt snapshot with a later file that contains a record at the client's cursor
- **THEN** replay reads the new file and returns that record with the normal continuation cursor
