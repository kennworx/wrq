## ADDED Requirements

### Requirement: Unknown image use during prepared builds

The combined runner SHALL reserve an unresolved image-use scope before spawning the client for a new prepared Compose or declared base image build generation. It SHALL reserve outside the admission guard and SHALL NOT record exact build inputs or change sweep eligibility.

#### Scenario: No new generation

- **WHEN** a job joins an existing generation or reuses a present output
- **THEN** the runner does not reserve another scope

#### Scenario: Capacity or write failure

- **WHEN** a new individual scope does not fit
- **THEN** the runner may spawn only after persisting or finding the shared unresolved overflow marker
- **AND** no generation's settlement clears that marker
- **AND** if neither the reservation nor the marker can be recorded, or the journal is unavailable, the runner refuses to spawn

#### Scenario: Definitive settlement without input evidence

- **WHEN** the runner knows that the generation can no longer consume images
- **THEN** it folds its individual scope into the durable unknown cutoff

#### Scenario: Settlement is ambiguous or cannot be written

- **WHEN** the reply is lost, only an uncontained client exit is seen, or the cutoff update fails
- **THEN** the scope stays unresolved across runner restart
