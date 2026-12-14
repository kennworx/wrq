## Why

A low median hid a burst that could saturate an overbooked pool (#1287).

## What Changes

Reserve CPU bursts throughout overbooked attempts and guard large staged borrowers. Show the reservation when a job waits.

## Capabilities

### New Capabilities
- `overbooked-cpu-burst`: Reserve burst CPU in load-aware pool admission.

## Impact

Tests and lent pools with `admit_by_load` enabled. No configuration or API shape change.
