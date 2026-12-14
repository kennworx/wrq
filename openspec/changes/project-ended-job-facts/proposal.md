## Why

The schema-9 summary cannot supply the ended list and Stats without rereading the full record (#1634).

## What Changes

- Add the missing typed scalars and ordered child rows in schema 10, with indexes for cursor, worktree and Stats windows.
- Extend the existing bounded backfill. Keep the legacy payload and leave list, Stats, detail and save paths in place.

## Capabilities

### Modified Capabilities

- `ledger`: project the durable facts needed by the ended list and Stats.

## Impact

The schema fence still applies. Use the pre-schema backup for older binaries; do not deploy them on the migrated ledger.
