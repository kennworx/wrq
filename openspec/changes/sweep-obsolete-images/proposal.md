## Why

Job builds and dangling layers accumulate on the engine and make inventory reads slow (#1246, #1248).

## What Changes

- Sweep unused old job images and managed dangling images without blocking the service loop.
- Protect prepared builds before create, including tokenless starts, without changing admission dispatch. Runner version retention moves to #1291.

## Capabilities

### Modified Capabilities

- `image-retention`: automatic runner-local sweep.

## Impact

Runner maintenance, host config, and operator guidance. Declared base-image pruning is unchanged.
