## Why

The load gate can hold waiting jobs while both pools are idle because it reserves each running job's whole-run CPU peak, including phases far in the future (#1422).

## What Changes

- Use sampled CPU use and a bounded clean-profile forecast for running members of both pools.
- Let complete, quiet observations end long ramps early; keep the brake, settling interval, and load freeze.

## Capabilities

### New Capabilities

- `bounded-load-reservations`: Releases running CPU reservations that neither recent use nor near-term history supports.

## Impact

Changes the coordinator's sample feed and the ledger's load-aware admission. No configuration or stored schema change.
