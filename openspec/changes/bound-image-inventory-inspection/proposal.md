## Why

A configured-image inventory can outlast the startup recording deadline on engines with thousands of images, leaving runner-version retention without a complete record (#1299).

## What Changes

- Bound image inventory inspection calls, report recording progress, and keep batch argument lists out of diagnostics.

## Capabilities

### Modified Capabilities

- `runner-deployment`: Bound and report post-ready image inspection independently of the live-switch wait.

## Impact

Runner image recording, sweep, and cleanup inventory reads.
