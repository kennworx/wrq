## Why

The internal typed exec-list candidate loses per-container memory in retained ended-attempt detail samples (#1822, part of #1684 and #1618).

## What Changes

- Add typed rows for per-container memory and a separate readiness checksum in ledger schema 16.
- Backfill through the existing bounded scan without taking earlier projections out of service.
- Reconstruct per-container memory for the internal candidate only. Other telemetry, serving and the wire contract are unchanged.

## Capabilities

- Modified: `ledger` — retain exact per-container memory within ended-attempt detail samples.

## Impact

This schema-raising change uses the existing backup and rollback procedure.
