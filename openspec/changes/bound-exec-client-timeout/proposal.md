## Why

On the job host, a Docker exec of `/bin/true` in `wrq-runner` also hung while the version HTTP endpoint answered. The exec path can stall without any request to the coordinator socket. Retrying a timed-out exec call for ten minutes hides that distinction. See #1340.

## What changes

- Report a Docker exec call deadline immediately instead of starting another exec call in the reconnect window.
- Try HTTP once for supported reads when an address is configured. Do not replay a mutation when its outcome is unknown.

## Capabilities

### Modified Capabilities

- `client`: distinguish an exec deadline from other connection faults.

## Impact

Client diagnostics and transport selection only; no runner restart, socket handover, or wire protocol change.
