## Why

Each runner must reconcile its labelled resources with the coordinator after a host restart or loss of contact.

## What Changes

- Send active and explicitly retired attempt identities to each runner for its orphan sweep.
- Preserve accepted starts across older snapshots and apply the existing host and grace filters.

## Capabilities

### Modified Capabilities

- `host-pool`: Runner orphan reconciliation uses coordinator attempt identities.

## Impact

Runner retention requests and host-local maintenance.
