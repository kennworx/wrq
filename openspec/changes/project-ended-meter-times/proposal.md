## Why

The schema-11 ended exec-list candidate cannot recover the exact meter timestamps preserved by the legacy reply. Add them without changing the serving path (#1684, part of #1618).

## What Changes

- Append typed meter timestamps and a readiness checksum in ledger schema 12.
- Backfill the timestamp pair in the existing bounded backfill and invalidate it with the older projections.

## Capabilities

### Modified Capabilities

- `ledger`: project both exact public meter timestamps for ended jobs.

## Impact

The coordinator ledger advances to schema 12. Keep the pre-schema backup for an older binary. The public exec list and keyed detail paths are unchanged.
