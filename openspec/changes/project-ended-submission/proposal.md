## Why

Schema 10 projects the facts used by HTTP lists and Stats, but previous exec-list clients require the original submission arguments and tree. Those fields need typed storage before exec list can leave the payload path (#1683, part of #1618).

## What Changes

- Add a job-tree column, ordered argument rows and a schema-11 readiness checksum.
- Extend the existing bounded backfill and invalidation without changing public reads or the legacy payload.

## Capabilities

### Modified Capabilities

- `ledger`: project ended-job args and tree from the retained payload.

## Impact

The coordinator ledger advances to schema 11. Keep the pre-schema backup for an older binary. The exec-list cutover is #1684.
