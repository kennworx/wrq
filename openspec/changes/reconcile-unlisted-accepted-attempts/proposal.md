## Why

A start the runner accepted stays protected from the orphan sweep until the coordinator retires it. When the runner has no local state for it (its state directory is gone or was never written) and the coordinator never lists it, nothing ever retires it, and nothing sweeps its labelled containers, networks and volumes.

## What Changes

- Give each accepted start a sequence number from a counter that only grows, kept with the accepted record.
- The runner reports its instance id and highest sequence in each `runner-retain` reply. The coordinator echoes the last reply it received as the coverage of its next snapshot.
- The runner stops protecting an accepted attempt without local state when the snapshot covers it and does not list it. The existing orphan grace period then decides when its resources go.

## Capabilities

### Modified Capabilities

- `host-pool`: Runner orphan reconciliation also settles accepted attempts that the coordinator does not list.

## Impact

The `runner-retain` request and reply, the runner's accepted record, and the runner's sweep.
