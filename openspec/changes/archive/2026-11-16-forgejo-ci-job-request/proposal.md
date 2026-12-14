## Why

A waiting Forgejo CI job must become a container job request before the coordinator can place it. Step 3a of #63 builds that request as a pure value; starting it follows.

## What Changes

Add the CI host-config fields (priority, CI cap, grace, runner image, registration file, config directory) with defaults, and a pure function from a waiting job's handle, repository and profile to the one-job container job request. The generated runner config gains `runner.timeout` set to the CI cap.

## Capabilities

### New Capabilities

- `forgejo-ci-job`: The one-job container job request for a waiting CI job.

### Modified Capabilities

None.

## Impact

`ForgejoConfig` gains fields with defaults, so existing host configs and snapshots still read. No container is started, nothing is polled and no coordinator wiring changes.
