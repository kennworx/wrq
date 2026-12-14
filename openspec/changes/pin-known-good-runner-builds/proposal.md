## Why

Crash-loop fallback (#1060) needs its known-good builds to survive retention. A legacy volume binary can run a pruner that has no selective pin, so it cannot serve as an enrolled fallback target (#1469).

## What Changes

- Advertise pin support in `wrq version --check` and require it for known-good enrollment.
- Skip pin-unaware volume binaries at ordinary startup while pins are at risk, without withholding launcher variables.
- Keep the launcher's two most recently qualified builds in daily build retention.

## Capabilities

### Modified Capabilities

- `runner-deployment`: capability-gated known-good pins in the state volume.

## Impact

Runner launcher and volume binaries; no ledger schema or protocol change. Crash-loop detection and selection are delivered separately by #1060.
