## Why

A planned standalone runner restart must not drop the filtering socket of a
Forgejo one-job. Only the pool coordinator can hold new admissions.

## What Changes

- Document a restart-only upgrade order for the coordinator and each runner.
- Extend the local Quadlet restart guard to use the owning pool coordinator.
- Verify that a replacement runner adopts the same live job container.

## Capabilities

### Modified Capabilities

- `runner-deployment`: Guard a planned standalone runner restart in a pool.

## Impact

Pool operator procedures and local Quadlet restart tooling. No live switch,
HTTP API change or ledger migration.
