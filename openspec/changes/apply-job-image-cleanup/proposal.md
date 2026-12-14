## Why

The read-only preview from #1250 identifies the old job images but cannot clear the one-time backlog. #1296 adds a guarded operator apply.

## What Changes

- Apply the preview in one request only with both explicit flags and a held, drained queue.
- Fence the participating runner, re-inspect and remove by immutable ID in bounded batches, and report progress and acknowledged results.

## Capabilities

### Modified Capabilities

- `image-retention`: one-time cleanup apply on an engine with one participating runner.

## Impact

CLI, coordinator, runner image sweep, and operator guide. Shared-engine apply is unsupported.
