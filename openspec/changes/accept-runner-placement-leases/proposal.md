## Why

The independent placement expiry enforcer can stop an attempt after its local deadline. The runner must receive and persist that deadline, and must not launch or report on an expired lease.

## What Changes

- Advertise the runner capability only with a live enforcer on the same engine.
- Add a dedicated leased start and renewal entry for ordinary container attempts, and fence engine start and reports against the locally held deadline.
- Leave coordinator dispatch, the legacy host-loss path, and CPU holds unchanged.

## Impact

- `host-pool`: specify runner-side receipt, expiry and reporting.
- The runner exec contract gains optional lease fields and two verbs. No host configuration keys are added.
