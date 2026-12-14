## ADDED Requirements

### Requirement: Isolate named forge polling

The coordinator SHALL poll each configured forge on the host independently. A forge's poll SHALL
only update, withdraw or forget its own handles. Job IDs, metadata lookups and admission history
SHALL distinguish different forge names even when the handles, repository IDs and runs coincide.

#### Scenario: Two forges report the same waiting handle

- **WHEN** two named forges of the same kind report the same handle
- **THEN** both jobs enter the shared queue with distinct IDs
- **AND** an authoritative omission by one forge cannot withdraw the other forge's job

### Requirement: Retain a CI job's forge name

A CI job SHALL retain the name of its originating forge through reload, restart and settlement.
Outcome lookup SHALL use that forge, and SHALL NOT read another forge if the origin is unavailable.
An older job without a forge name SHALL still load and use its single configured forge.

#### Scenario: Equal task IDs after restart

- **GIVEN** two forges disagree about the conclusion for the same task ID
- **WHEN** a restarted coordinator looks up the outcome of a job it already admitted
- **THEN** it reads the conclusion from the job's originating forge only
