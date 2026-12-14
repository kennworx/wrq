## Why

Tests-pool staging can block a job with room on idle TLA CPUs. The synthetic reproduction of #1395 showed how the staging check can block two CI jobs, which then hold five container jobs behind them. It did not use the historical snapshot.

## What Changes

- Admit container and opted-in CI jobs directly to either shared pool, using the same admission checks and each pool's own inputs.
- Let a job that fits a shared pool pass an earlier job that fits neither, and report the reasons when neither fits.
- Keep the lent CPU reservation through an uncertain create. Reclaim still moves live borrowers to the tests pool without stopping them.

## Capabilities

### New Capabilities

- `shared-pool-placement`: admission, waiting reasons and direct starts across the tests and lent pools.

## Impact

The host ledger, local coordinator start path and queued-job status. No new configuration, API or storage format.
