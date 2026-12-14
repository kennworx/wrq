## ADDED Requirements

### Requirement: Pre-schema ledger backup

Before starting a version whose schema is higher than that of the existing ledger, the runner launcher SHALL publish a consistent, durable SQLite snapshot in `backup-pre-schema-<n>/state.sqlite`, log the source and target schemas and the backup path, and retain the three latest pre-schema backups. It SHALL refuse to start that migration if the backup cannot be made.

#### Scenario: A schema raise has committed WAL data

- **GIVEN** the existing ledger has committed data in its WAL
- **WHEN** the launcher starts a version whose schema is higher than the existing ledger's
- **THEN** the snapshot is published before the candidate starts, and the snapshot includes that WAL data without requiring sidecar files

#### Scenario: The schema is unchanged

- **WHEN** the launcher starts a version that uses the existing ledger schema
- **THEN** it does not take a pre-schema backup

#### Scenario: Backup publication fails

- **WHEN** a required snapshot cannot be published
- **THEN** the launcher reports the failure and does not start the schema-raising version
- **AND** if it was a volume candidate, the launcher records a `failed` marker before selecting a compatible fallback, so a subsequent reload cannot select the refused candidate
- **AND** if the marker cannot be recorded, the launcher reports both errors and skips every volume executable and tries only the image fallback, with live version switches disabled until restart

#### Scenario: A stop arrives during the backup

- **WHEN** a stop interrupts a pre-schema backup
- **THEN** the launcher does not start the candidate or replace it with a fallback
- **AND** the next backup attempt can reclaim abandoned launcher-owned staging files without removing operator files

#### Scenario: A shared-ledger candidate is given up

- **WHEN** the launcher gives up a schema-raising volume candidate that wrote directly to the shared ledger
- **THEN** its `failed` marker names the backup and does not claim that the backup was restored
- **AND** early-exit apply settlement receives the same backup disposition before deciding whether the predecessor can read the committed schema
- **AND** an older volume version is skipped if it cannot read the committed schema
