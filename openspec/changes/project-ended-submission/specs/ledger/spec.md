## ADDED Requirements

### Requirement: Project ended-job submission arguments and tree

Schema 11 SHALL add a nullable job tree, ordered argument rows and a nullable submission projection checksum without changing the legacy payload, HTTP responses or exec-list responses. A missing schema-11 checksum SHALL mark these fields pending even when schema-10 facts are ready. A reader needing those fields for a pending job uses the legacy payload.

#### Scenario: Upgrade a populated schema-10 ledger
- **WHEN** the coordinator opens a schema-10 ledger
- **THEN** schema 11 is installed atomically without scanning the history, existing schema-10 read keys remain valid, and args and tree are pending until the bounded backfill commits them

#### Scenario: Project the original submission
- **WHEN** a backfill batch commits a job whose payload still matches
- **THEN** the typed tree preserves the path spelling and the typed arguments preserve every string in its original order, including an empty list

#### Scenario: Invalidate projected submission fields
- **WHEN** a ready job's payload or a legacy attempt changes
- **THEN** the schema-11 checksum and tree are cleared and its argument rows are removed until backfill publishes the replacement
