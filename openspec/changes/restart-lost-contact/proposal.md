## Why

After a coordinator restart, the first clock tick can clear a persisted lost-contact job without a runner reply or expire it using the old grace timestamp (#1425).

## What changes

- Restart the grace for jobs already in lost contact without clearing their status.
- Keep hosts unavailable until they answer; leave ordinary host-loss settlement and CPU holds unchanged.

## Impact

- `host-pool`: recovery and grace display across a coordinator restart.
