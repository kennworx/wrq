## Why

The 23:55 burst in #1509 left both pools almost idle while jobs waited, then saturated both. A startup lull is not spare capacity for overbooking.

## What Changes

- Prefer a fit by declaration in either eligible pool to overbooking.
- Use the remaining startup profile peak for ramps, not just the next minute, and check the newcomer's peak before the ramp cap. Do not end a ramp in a lull before it first reaches its settled level.
- Keep the load thresholds, start confirmation, settling window, and freeze/thaw rules.

## Capabilities

- `declaration-first-overbooking`: order admission and count upcoming startup demand in either shared pool.
