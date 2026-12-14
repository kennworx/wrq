## Why

The scheduled image sweep bounds future growth; operators need to inspect and clear the existing job-image pile on demand (#1250).

## What Changes

- Add a read-only `wrq images clean-job-images` preview that reuses the sweep protections and inspects images in bounded batches.
- Refuse apply requests until part 4b (#1296).

## Capabilities

### Modified Capabilities

- `image-retention`: previewed manual cleanup on the single-host runner.

## Impact

Adds a CLI command and runner-local operations. Existing base image and runner version retention are unchanged.
