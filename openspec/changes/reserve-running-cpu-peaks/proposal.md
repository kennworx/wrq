## Why

The load gate can overbook a pool while incumbent Jobs are between CPU-heavy phases. A low load reading and short forecasts do not reserve their recurring demand (#1329).

## What Changes

- Keep the historical CPU peak floor for all running pool members, not only those admitted by overbooking.
- Show the running forecast sum alongside the newcomer's burst and available headroom.

## Capabilities

### New Capabilities

- `running-cpu-peak`: Keep a clean-history CPU floor for running pool members during load-aware admission.
