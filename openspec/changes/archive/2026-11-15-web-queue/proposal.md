## Why

The coordinator exposes job records and bounded logs, but has no page for inspecting them.

## What Changes

Serve a React queue and job page with a windowed log viewer from the coordinator image.

## Capabilities

### New Capabilities
- `web-queue`: Queue, job and log views.

### Modified Capabilities
- `coordinator-api`: Filter log windows and tails by stream.

## Impact

The runner image builds static web assets and the coordinator serves them alongside its API.
