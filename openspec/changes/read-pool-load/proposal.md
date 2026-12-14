## Why

Host CPU pressure includes reserve and non-pool CPUs; it cannot tell how busy a pool is (#1207).

## What Changes

Report and retain CPU busy percentages for the tests and lent pools, without changing admission.

## Capabilities

### New Capabilities

- `pool-load`: Observe and retain CPU busy percentages by pool.

## Impact

Runner observations, `/api/hosts`, Hosts, and the allocation sample store.
