## Why

The image sweep cannot infer which build produced a dangling image from inherited labels. It also needs to distinguish base-image use from per-run build output. This step of #1759 collects those facts without changing deletion.

## What Changes

- Record local base-image identities and build results in a runner-local `image_uses` table.
- Leave existing attempt state and image removal behavior unchanged. Reading the table for retention and pruning stale rows are the next step of #1759.

## Capabilities

### Modified Capabilities

- `image-retention`: Record image provenance at build time.

## Impact

Runner state and its Compose and prepared build paths. No API or host setting changes.
