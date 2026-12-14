## Why

CPU use can fall when runnable work waits for CPU. Record stall independently of use and throttling (#1186).

## What Changes

Keep CPU pressure with raw samples and show it in run figures and on the Hosts page. Admission is unchanged.

## Capabilities

### New Capabilities

- `cpu-pressure`: Record and show CPU pressure for hosts and attempts.

## Impact

Runner sampling, metric store, host config, and the job detail and Hosts pages.
