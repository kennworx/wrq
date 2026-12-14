## Why

An opted-in job can lose its result even though the placement fence prevents the old attempt from executing or reporting. It should be able to start again without reviving the old attempt (#1690, part of #1363).

## What Changes

- Requeue fenced losses with a fresh attempt identity and the original queue entry, up to the configured loss limit.
- Dispatch successors only through fenced preparation on a runner advertising successor support.
- Keep legacy loss terminal and keep old reservations until the owning runner proves cleanup.

## Capabilities

### Modified Capabilities

- `host-pool`: Fenced take-back can requeue an opted-in job without releasing its old reservation.

## Impact

Pool coordination, runner capability negotiation, the pool configuration and operator documentation.
