## Why

The Running table uses three columns for model-check progress even when only container jobs are running. Issue #1408 asks to use that space for CPU use.

## What Changes

- Show container jobs' sampled CPU use and latest reading against their CPU allocation.
- Show States, Rate and ETA only when the Running table includes a model job.
- Carry only a bounded CPU series in running jobs' list records; keep job detail unchanged.

## Impact

The queue page and `GET /api/jobs`; no new runner measurements.
