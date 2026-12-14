## Why

Operators need to see what holds the ledger and use finished jobs to answer sizing questions (#67).

## What Changes

- Add read-only hosts, history and host config views using the coordinator API.
- Leave configuration run history to #87, as directed on #67.

## Capabilities

### Modified Capabilities

- `web-queue`: add the remaining read-only views.

## Impact

The web page and coordinator's static page routes change.
