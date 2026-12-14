## Why

The Stats job names table is too wide and repeats model checks by name. Issue #1116 asks for a compact job overview and separate details.

## What Changes

- Show job groups on Stats and move the full figures and verdicts to detail routes.
- Keep host totals, allocation figures, filters and the sizes table on the overview.

## Capabilities

### Modified Capabilities

- `web-queue`: compact Stats job overview and linked details.

## Impact

The web UI uses the existing Stats API; the coordinator serves the UI on the new routes.
