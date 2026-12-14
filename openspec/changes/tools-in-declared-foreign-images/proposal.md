## Why

Container jobs that declare a base image need the shared tools installer without inheriting the generic job image (#1128).

## What changes

- Allow `tools = true` on a declared base image. Check the exact image before starting the service.
- Bind the runner version's scripts read-only for foreign images and require the service to select the wrapper explicitly.
- Preserve uncertainty handling for a probe whose removal is not confirmed. Leave Forgejo workflow containers and bundled entries unchanged.

## Capabilities

### Modified capabilities

- `tools-volume`: the existing namespace and volume now work with a declared foreign image.
