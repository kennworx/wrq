## ADDED Requirements

### Requirement: Report sequenced level facts
The runner SHALL report level records and resource heartbeats with their sampling
resolution as sequenced facts in the versioned attempt envelope. The coordinator
SHALL persist them using its Store, idempotently for an attempt id and sequence,
and SHALL apply the Store's per-run merging cap.

#### Scenario: Repeated observation
- **WHEN** the coordinator receives a level or heartbeat fact twice
- **THEN** it stores that sequence once, including after earlier records were merged
- **AND** ordered reads retain the sample's resolution and resource values

#### Scenario: Runner transport spool
- **WHEN** a supervisor appends facts while its engine runs
- **THEN** complete JSON lines survive a kill and can be replayed without the engine
- **AND** an incomplete trailing line is ignored until complete

#### Scenario: Spool is the only runner series storage
- **WHEN** an attempt records progress or resumes a checkpoint
- **THEN** the runner writes and transports sequenced facts without creating or copying a series database or database snapshot
- **AND** the coordinator supplies the previous level baseline for a resume

#### Scenario: Previous protocol
- **WHEN** a protocol 3 peer talks to a protocol 4 service
- **THEN** its requests and observations remain accepted
- **AND** protocol 2 receives an update diagnostic
