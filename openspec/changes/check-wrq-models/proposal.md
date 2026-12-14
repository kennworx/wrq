## Why

wrq needs a place to check its own protocols before adding distributed coordination models. See #1375.

## What Changes

- Add a documented model directory and a finite example counter.
- Queue the short and deep recipes on wrq; run only the short check inside the gate.

## Capabilities

### New Capabilities
- `wrq-models`: conventions and checks for wrq's protocol models.

### Modified Capabilities

## Impact

The gate gains a pinned Quint CLI and a bounded model step. No runner change or deploy is required.
