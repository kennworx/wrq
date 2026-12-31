## Why

The image pile on the job host grew to thousands of images before it was noticed (#1246). #1249 makes the sweep's results and continued growth visible without asking the engine on each status read.

## What Changes

- Show image count, estimated size, wrq-produced count and the last image sweep in `wrq status`, `wrq version --runner`, and the Hosts page.
- Mark hosts above `image_count_warn` (default 300) and explain a sweep that removed nothing while still above it.

## Capabilities

### Modified Capabilities

- `image-retention`: report host image hygiene without changing cleanup policy.

## Impact

Host config, the runner's scheduled sweep, coordinator and client replies, and the Hosts page.
