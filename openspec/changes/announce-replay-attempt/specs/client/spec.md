## ADDED Requirements

### Requirement: Attempt-aware replay

When a replay response identifies the current attempt, the client SHALL send that attempt with the next replay cursor. When the current attempt is greater than one, the client SHALL announce its number once on the notice channel, separate from job output. If the coordinator reports that the attempt changed, the client SHALL announce the new attempt and consume the response from the beginning of that attempt, resetting its local cursor.

#### Scenario: Following a multi-attempt job
- **WHEN** replay begins at attempt 2 and continues in the same attempt
- **THEN** the notice channel says `attempt 2` once and subsequent requests carry attempt 2

#### Scenario: An attempt changes during replay
- **WHEN** a response identifies attempt 3 and reports an attempt change
- **THEN** the notice channel says `attempt 3 started` and replay continues from the new attempt's first output

#### Scenario: A single attempt
- **WHEN** replay identifies attempt 1 and no attempt change
- **THEN** no attempt notice is printed

#### Scenario: An older coordinator
- **WHEN** replay responses omit the attempt
- **THEN** replay and its output remain unchanged
