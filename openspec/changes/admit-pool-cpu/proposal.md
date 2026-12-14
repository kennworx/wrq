## Why

Issue #960 admits tests-pool jobs by counted CPU use, while retaining declared CPU quotas. The Manager split the work into a pure ledger input, coordinator wiring, and presentation.

## What Changes

- Add a host setting selecting the stored CPU percentile and a pure ledger input for counted CPUs.
- Later changes wire measured demand and live use to that input and expose the counted and declared values.

## Capabilities

### Modified Capabilities

- `host-config`: select the stored CPU percentile.
- `ledger`: count supplied CPU observations for tests-pool fit and thaw.

## Impact

Host config, its API contract, and the ledger. The coordinator supplies no observations in this step; missing observations count as declared.
