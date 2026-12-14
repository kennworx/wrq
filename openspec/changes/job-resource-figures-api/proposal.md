## Why

Clients need a job's resource figures and the coverage of their underlying samples.

## What Changes

Expose the job's attempt figures, aggregate, coverage and recent grouping-key summary on its detail API. Keep the job readable when the metric store is unavailable.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `coordinator-api`: Job detail carries resource figures.

## Impact

The coordinator's job detail endpoint and metric-store reads. The job page follows separately.
