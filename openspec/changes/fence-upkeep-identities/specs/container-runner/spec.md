## ADDED Requirements

### Requirement: Identity exclusion during orphan upkeep

Orphan upkeep SHALL serialize removal of attempt state and attempt-owned paths with creation of the same identity. Recovery SHALL reject a symlinked state file or a saved attempt ID different from the fenced ID. Removal by a reusable Docker volume name SHALL serialize with its reuse by a start and SHALL recheck ownership under that exclusion. An earlier inventory alone SHALL NOT authorize name-keyed removal. If removal returns an uncertain result, the runner SHALL refuse reuse in that process and SHALL NOT publish cleanup or release backing directories while the volume still belongs to the attempt. An explicit daemon in-use refusal SHALL allow retry without reserving the name. A start refusal SHALL NOT expose the resolved name.

#### Scenario: An unrelated start overlaps orphan removal

- **WHEN** removal of an orphan volume is in flight and a different attempt starts without that volume name
- **THEN** the deletion does not hold a runner-wide resource fence or delete the new attempt's resources

#### Scenario: A start reuses an orphan volume name

- **WHEN** removal by volume name is in flight and a different attempt claims that name
- **THEN** the claim cannot complete before the deletion releases the name
- **AND** when the claim wins first, the sweep does not use stale ownership to delete its replacement

#### Scenario: An orphan volume's removal is deferred after restart

- **WHEN** the orphan sweep cannot remove a volume that may still expose scratch backing
- **AND** it cannot safely identify the backing path from recovered state
- **THEN** it skips scratch directory removal for that pass, and retries on later upkeep

### Requirement: Durable storage for unsettled volume-name reservations

The runner state store SHALL support one reservation per volume name, retaining the exact supplied owner evidence and reservation time without expiry. Writing a new reservation SHALL NOT replace one already held. Release SHALL match the same reservation, even if a replacement has the same name, evidence and time. Restoring the records SHALL NOT change production removal or settlement.

#### Scenario: The store reopens

- **WHEN** the runner state is opened without a prior reservation store
- **THEN** no volume names are reserved in durable storage
- **AND** after a reservation is saved, reopening restores its exact name, owner evidence and reservation time

#### Scenario: A reservation write fails

- **WHEN** a reservation write or release fails
- **THEN** the caller receives an error and the prior reservation state remains intact

#### Scenario: A stale release refers to a reused name

- **WHEN** a release refers to an earlier reservation of the same name
- **THEN** the replacement remains held

### Requirement: Restored reservations fence volume reuse

Before opening for starts, the runner SHALL restore the unsettled volume names from existing durable storage. It SHALL refuse to open if that storage cannot be read. An absent reservation store SHALL add no holds and SHALL NOT be created by the reader.

#### Scenario: A start resolves to a reserved name after restart

- **GIVEN** an unsettled volume-name reservation in the runner state
- **WHEN** the reopened runner claims a project name or prepares a Compose attachment using that resolved name
- **THEN** the existing name fence refuses reuse before the claim or attachment
- **AND** the refusal does not expose the resolved name
- **AND** unrelated names remain eligible for starts
