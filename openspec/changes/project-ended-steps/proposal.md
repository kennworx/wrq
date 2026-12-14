## Why

The internal typed exec-list candidate loses retained attempt steps (#1812, part of #1684).

## What Changes

- Add ordered step rows and a readiness checksum in coordinator ledger schema 14.
- Backfill through the existing bounded projection scan, leaving earlier ready fields intact.
- Reconstruct the exact steps on the typed candidate only. Serving reads and wire shapes stay unchanged.

## Capabilities

- Modified: `ledger` — retain ordered ended-attempt steps in the typed projection.

## Impact

Schema-raising deployments still require the existing backup and rollback procedure. No sample or other telemetry projection is included.
