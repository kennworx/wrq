## Why

Automatic freezing can disrupt jobs that use timers, hold locks, or are subject to Forgejo's wall-clock timeout.

## What Changes

- Require explicit freeze readiness for both automatic freeze policies. Forgejo CI can opt into load freeze only, where its cumulative pause is bounded.
- Show the opt-in and explain when a saturated tests pool has no freeze-ready job.

## Capabilities

### New Capabilities

- `freeze-ready`: job opt-in for automatic freezing.

## Impact

Container job files, Forgejo workflow labels and runner registration, the tests-pool freeze policies, and the job and Hosts pages. The legacy Forgejo host list remains accepted but has no effect.
