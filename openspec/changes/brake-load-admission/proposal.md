## Why

Per-job CPU use can fall as the host stalls, so it cannot tell wrq when to stop adding work. Issue #1187 adds the brake, without adding overbooking.

## What Changes

- Add an off-by-default pool load brake for a single host with a limit-mode tests pool.
- While engaged, hold tests-pool admissions and leave running jobs alone.
- Explain pool load waits and show brake duration and held admissions in Stats.

## Capabilities

### New Capabilities

- `load-admission-brake`: Hysteretic admission brake based on tests pool load.

### Modified Capabilities

None.

## Impact

Host config, the ledger, waiting views, and host allocation figures.
