## Why

Younger small jobs can repeatedly take each slice of actual room, leaving an older CPU-heavy job queued for hours (#1617).

## What Changes

Reserve CPU room for an aging eligible head of the general side under load admission. Preserve other eligible placement options and show the reservation in waiting reasons.

## Capabilities

### Modified Capabilities

- `load-overbooking`: age shared CPU room reservations without changing how actual room is measured.

## Impact

Host admission and waiting reasons. The new setting has a default; staged rollout leaves the deployed host config unchanged.
