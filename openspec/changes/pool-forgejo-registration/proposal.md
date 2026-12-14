## Why

Forgejo CI cannot use idle pool capacity while pinned to the host supplying the coordinator's forge settings. Other runners must not receive credential values from the coordinator.

## What Changes

- Add an opt-in `registration_secret` to the existing named Forgejo table. The coordinator keeps the settings host's platform constraint but drops the host pin for opted-in jobs that do not need host-local files.
- Send the registration name only. The executing runner resolves it locally and refuses an unavailable registration.
- Preserve the pin for a legacy registration path, configured CA file or non-default Docker socket.

## Capabilities

### Modified Capabilities

- `forgejo-ci-job`: runner-local registration references and ordinary pool placement.

## Impact

The coordinator's forge config, the pool scheduler's CI inputs, the runner start payload and the pool operator guide. Update runners and baked fallbacks before enabling the new key. No runner host config changes are needed.
