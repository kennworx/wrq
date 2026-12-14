## Why

Attempt directories and input archives account for gigabytes of disposable state. #1614 keeps the data the views need for a short window without deleting any active job's files.

## What Changes

- Add one optional `[retention]` host-config block, with three-day attempt and archive defaults.
- Expire coordinator-confirmed attempt directories in the combined service and age out unreferenced archives. Report the estimated disk freed.
- Leave split-host attempt-directory pruning to #1628 and per-kind host size reporting to a separate change.

## Capabilities

### Modified Capabilities

- `container-runner`: Coordinator confirmation and age govern attempt-directory expiry.
- `coordinator-api`: Age governs the removal of unreferenced inputs.

## Impact

The state volume, host config, log replay, and the retention sweep; no host API shape change.
