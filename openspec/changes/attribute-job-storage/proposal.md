## Why

Job disk use must be attributed to the guarded filesystem it occupies, without guessing when
several filesystems or inaccessible host paths make attribution uncertain (#887).

## What Changes

- Accept optional host-to-runner storage path mappings in the disk configuration.
- Provide the attribution rule and canonical path evidence for later sampling work.
- Preserve the existing page configuration contract. Sampling and presentation follow separately.

## Capabilities

### Modified Capabilities

- `host-config`: storage path mappings.
- `container-runner`: guarded filesystem attribution.

## Impact

Host configuration, runner attribution logic and operator documentation. No deployment mount or
job disk sampling is introduced in this step.
