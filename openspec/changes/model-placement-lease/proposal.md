## Why

#1378 checks the placement lease before #1363 and #1372 implement it. A lost reply or a restart must not turn one Job into two executing attempts or make an expired result authoritative.

## What Changes

- Model expiry, take-back, restart and reply fencing in Quint.
- Check eventual settlement and a stable terminal result in TLC. No runtime behavior changes.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `wrq-models`: add placement-lease verification to the model suite.

## Impact

The Quint gate gains one model and the deep recipe gains one TLC Job.
