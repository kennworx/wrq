## Why

An attempt can have a saved end while the runner is still removing its resources. Showing it as Running makes its absent live readings look like sampler failures (#1704).

## What Changes

- Show such jobs as Cleaning up on the page, `wrq status` and `wrq ls`.
- Keep the existing reservation and verdict rules; cleanup retry changes are separate.

## Capabilities

### Modified Capabilities

- `client`: distinguish cleanup from execution in status and list.
- `web-queue`: show cleanup separately from live CPU data.
