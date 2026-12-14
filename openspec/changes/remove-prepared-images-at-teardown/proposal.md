## Why

Unused prepared Compose build images should not have to wait for the periodic sweep (#1247).

## What Changes

- Queue only image IDs from the settled attempt's exact claim, after container cleanup.
- After a configurable two-minute grace, try guarded, non-forced removal off the service loop.

## Capabilities

### Modified Capabilities

- `image-retention`: add runner-side teardown removal of prepared images.

## Impact

No readiness, start protocol, or base-image changes. The periodic sweep remains the fallback.
