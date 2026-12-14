## Why

The internal typed exec-list candidate retains timestamps and CPU readings but loses each detail sample's aggregate memory (#1816, part of #1684).

## What Changes

- Add aggregate memory to the existing detail sample rows and add a readiness checksum in ledger schema 15.
- Backfill through the existing bounded scan without taking earlier readers' rows out of service.
- Reconstruct the sample series on the internal candidate only. Keyed container readings, other telemetry, serving and wire behavior are outside this change.

## Capabilities

- Modified: `ledger` — retain exact aggregate memory for ended-attempt detail samples.

## Impact

Schema-raising deployments still require the existing backup and rollback procedure.
