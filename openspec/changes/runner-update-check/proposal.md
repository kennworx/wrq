## Why

The coordinator needs to discover a potential runner version without starting a build or waiting for the Forge on its queue loop.

## What changes

Add scheduled read-only Forgejo checks for a configured repository and branch, reporting gate evidence for the head. [The Coordinator’s split decision](https://git.pve.local/sergey/wrq/issues/1167#issuecomment-130204) assigns only the scheduled check to #1167 (part 2a). The update API, CLI, status, build and durable hold belong to #1215 (part 2b).

## Capabilities

### New Capabilities

- `runner-update-check`: scheduled runner update discovery and explicit gate evidence.

## Impact

Coordinator, host config and pve operator documentation. No change to version selection or publication.
