## Why

Issue #751 needs an hourly host-device measurement before later disk-wear work can be evaluated.

## What Changes

- An optional host block-device name enables hourly write sampling and sets a daily warning threshold.
- The runner retains recent samples in memory and stores UTC-day totals and counter baselines durably.
- Host views publish the measurements and alert level to the CLI and Hosts page.

## Capabilities

### Modified Capabilities

- `host-config`: device and warning settings.
- `container-runner`: host device write sampling and persistence.
- `host-pool`: host reports carry device write measurements.
- `client`: host command displays them.
- `web-queue`: Hosts page displays them.

## Impact

Runner maintenance, host configuration and local runner state, host transport and host views.
