## Why

A version that commits a schema migration and then fails startup can leave every fallback version unable to open the ledger. The December 3 incident required an operator to start the failed version again to recover service.

## What Changes

- Take a consistent pre-schema snapshot before the launcher starts a version that raises the ledger schema.
- Retain the latest three snapshots and record the applicable backup when a startup is given up.
- Document how operators can recover a ledger for a version that cannot be rolled back automatically.

## Capabilities

### Modified Capabilities

- `runner-deployment`: protect the ledger during launcher startup with a schema-raising candidate.

## Impact

Runner launcher, SQLite ledger startup, and the operator guide. This is part of #1231.
