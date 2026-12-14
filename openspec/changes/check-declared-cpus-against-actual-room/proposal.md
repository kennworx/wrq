## Why

In #1527, the tests pool saturated while the lent pool had room for an 8-CPU job.

## What Changes

Apply actual-room admission to either eligible pool under the existing `admit_by_load` setting. Prefer fits by declaration, and explain both pools when neither can admit.

## Capabilities

### Modified Capabilities

- `load-overbooking`: Compare declared CPUs with measured room at admission.
