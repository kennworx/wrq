## ADDED Requirements

### Requirement: Isolated schema publication

The isolated schema publication module SHALL check space for two copies and prepare a standalone pre-schema backup and a separate working ledger, reporting completed pages for each copy. It SHALL hold one connection to observe the original from before copying through disposition. For automatic schema raises selected at launcher startup, the combined service SHALL close all working ledger handles before authorizing publication and defer all public requests until it has opened the published ledger.

#### Scenario: A cooperative candidate migrates the working ledger
- **WHEN** a launcher-selected candidate would raise the ledger schema
- **THEN** the launcher requires both `handover: true` and `working_ledger: true` or refuses before copying and points to the stopped-runner backup and manual rollback procedure
- **AND** copy and migration progress advance the startup watch; only a publication-specific report matching the current launch identity can authorize publication
- **AND** on give-up before rename the launcher discards staging; after rename it records the failed start and reselects against the committed schema. A stop at the publication checkpoint discards staging without recording a failure

#### Scenario: Public requests wait for the published ledger
- **WHEN** the service reconciles against the private working ledger
- **THEN** HTTP and coordinator socket listeners stay passive, including an inherited listener
- **AND** reconciliation does not prune job inputs or checkpoints until the launcher confirms publication
- **AND** after closing the working ledger and receiving the launcher's publication confirmation, the service opens the final path, reports readiness, and starts consuming requests

#### Scenario: A resumed apply reaches its health deadline during isolated startup
- **WHEN** a schema-raising apply resumes at launcher startup and its health deadline expires before readiness
- **THEN** the candidate exits without executing its predecessor; the launcher settles the failure against the ledger on the committed side of the rename

#### Scenario: Publication commits once
- **WHEN** the caller has closed all candidate handles and authorizes publication of the migrated working ledger
- **THEN** the module folds any working WAL into the synced standalone database, checks the original connection's data version under continuous exclusive SQLite exclusion before converting the original out of WAL mode, and rechecks identity and data version before renaming with no original sidecars
- **AND** interruption or staging cleanup after that rename does not restore or discard the published ledger

#### Scenario: No commit point is reached
- **WHEN** the caller discards the working ledger, cancels at the publication checkpoint, or the original's path identity is observed to have changed, another SQLite connection has committed to the original, or another writer holds it
- **THEN** the module does not publish the working ledger, discards only the working database when released, and retains the original data and any completed pre-schema backup

#### Scenario: Cooperating pathname replacement
- **WHEN** cooperating code replaces the ledger by pathname
- **THEN** it uses the same path lock held by isolated publication through disposition; direct operator file replacement requires a stopped runner and no ledger access

#### Scenario: Preflight refuses an oversized raise
- **WHEN** two copies do not fit in available space
- **THEN** the module refuses before copying and reports the required and available byte counts
