## Why

Pool mode rejects hosts configured for load-aware tests-pool admission (#1350).

## What Changes

Accept `[admit_by_load]` for a pool host with a `limit` tests pool. Use its runner's load for that host's admission only. Host-local TLA CPU lending is specified separately by `pool-host-tla-lending`.

## Capabilities

### Modified Capabilities

- `host-pool`: Apply the tests-pool brake and overbooking rules per host.

## Impact

Pool config, coordinator admission and the pool operator guide. No wire format changes.
