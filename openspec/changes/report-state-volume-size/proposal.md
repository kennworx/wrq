## Why

Disk retention needs a per-host view of which state files are growing (#1629, part of #1612).

## What Changes

- Measure the runner's state volume by kind without delaying requests or changing any retention policy.
- Report the optional measurement in the host API, `wrq hosts` and the Hosts page.

## Capabilities

### Modified Capabilities

- `coordinator-api`: Hosts show the latest state volume measurement reported by each runner.

## Impact

Read-only runner measurement, optional runner and host wire fields, CLI and web presentation.
