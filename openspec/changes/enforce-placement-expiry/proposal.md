## Why

A pool runner restart leaves the job containers running. Placement leases need a separate process that can end those containers even while the execution service is down.

## What Changes

- Add a host-local placement expiry process that enforces a durable local deadline and records engine-confirmed removal.
- Provide an independent service unit for staged rollout. Do not change pool placement, advertise lease support, or change legacy host loss.

## Capabilities

### Modified Capabilities

- `host-pool`: add local placement expiry enforcement independent of the pool runner service.

## Impact

New operator command and example unit. No changes to existing configs or to coordinator and runner communication.
