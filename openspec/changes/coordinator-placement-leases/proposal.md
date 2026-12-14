## Why

A pool coordinator must not accept a late outcome from an expired placement, or forget a grant it may have sent before restarting.

## What Changes

- Journal issued grants before transport, negotiate the fail-closed leased start, and renew a live grant.
- Fence reports by attempt, runner and deadline; take back an expired placement without retrying or releasing its CPU hold.

## Capabilities

### Modified Capabilities

- `host-pool`: Coordinator-side placement lease negotiation, journaling, renewal and take-back.

## Impact

Pool coordinator state, runner recovery proof and optional timing in `pool.toml`. No change to `host.toml` or job files.
