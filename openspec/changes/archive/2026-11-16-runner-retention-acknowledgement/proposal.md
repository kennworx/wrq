# Runner retention acknowledgement

## Why
Accepted attempt protection must retire after coordinator acknowledgement without
letting a stale snapshot prune a new checkpoint. Builds must permit unrelated stops.

## What Changes
Use explicit finalized attempt identities to acknowledge retirement. Serialize
archive publication with pruning independently of polling and cancellation.

## Capabilities
### Modified Capabilities
- `host-pool`: acknowledgement and concurrent runner observation.

## Impact
Runner retention, locking and regression tests.
