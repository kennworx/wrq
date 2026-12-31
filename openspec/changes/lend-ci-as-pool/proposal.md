## Why

Issue #1311 (part of #1105) lets Forgejo CI use idle TLA CPUs. The filtering socket and synchronized moves are already in place, so reclaim can move a CI job before a model job takes those CPUs.

## What Changes

- Add `lend_ci_as_pool`, off by default and requiring `lend_tla_as_pool`.
- Keep the tests pool first. Eligible CI jobs may use the lent pool under the same CPU, load, memory and queue rules as other borrowers.
- Keep admitted CI borrowers reclaimable after the switch is turned off. Do not change the deployed host config.

## Capabilities

### Modified Capabilities

- `lent-pool`: admit CI behind a separate switch; include CI borrowers in reclaim and growth.

## Impact

Host config and its read-only API, the single-host ledger, and Forgejo CI admission. Builds on `lend-tla-as-pool` and the synchronized CI placement and moves from #1323.
