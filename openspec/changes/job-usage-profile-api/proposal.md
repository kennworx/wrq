## Why

The job detail API needs a view of typical CPU over time before admission uses it (#1075, step 1c).

## What Changes

Expose a recent-attempt CPU profile, coverage and running position or ended attempt series on job detail. The job page follows separately.

## Capabilities

### New Capabilities

### Modified Capabilities

- `coordinator-api`: job detail includes a usage profile.

## Impact

Job-detail HTTP responses and metric-store reads; admission is unchanged.
