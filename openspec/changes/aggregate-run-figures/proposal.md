## Why

Consumers need aggregate resource figures over attempts and recent eligible run figures.

## What Changes

Query aligned raw samples over attempt time ranges, reporting attempts with no raw samples in the range. Summarize recent eligible run figures for a grouping key. API and page presentation follow separately.

## Capabilities

### New Capabilities

- `aggregate-run-figures`: Aggregate raw readings and summarize recent run figures.

### Modified Capabilities

None.

## Impact

The coordinator's run-figures calculation and metric-store read path.
