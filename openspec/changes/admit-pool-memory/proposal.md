## Why

Issue #961 admits tests-pool jobs' memory by measured use while every job keeps its declared memory as a hard ceiling. Without a margin, a pool of jobs that all grow to their limits could exhaust the host; the overrun margin keeps room for one of them to do so.

## What Changes

- Add a pure ledger input for counted memory and the overrun margin, behind `admit_by_history.memory`.
- The single-host coordinator supplies measured demand and live use to it.
- A waiting pool job's reason and waiting numbers name the margin.

## Capabilities

### Modified Capabilities

- `ledger`: count supplied memory observations and the overrun margin for tests-pool admission.

## Impact

The ledger, the waiting numbers and their API contract, and the single-host coordinator. TLA, Quint and non-pool container memory, the container memory cap and the kernel limit are unchanged.
