## Why

Operators need to see which declared base image versions may be retired without risking queued or running jobs (#1148, part of #1035).

## What Changes

- Preview retention on a single host or a selected pool host with `wrq images prune --base-images`.
- Refuse apply until #1156 provides daemon completion and intake fencing.

## Capabilities

### Modified Capabilities

- `container-runner`: preview declared base image retention.

## Impact

CLI flags, coordinator and runner exec transport, and an internal host setting.
