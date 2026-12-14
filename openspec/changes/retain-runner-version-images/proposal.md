## Why

Runner version images accumulate across deploys, and version directory retention may be disabled by an older launcher. This implements #1291, part of #1246.

## What Changes

- Extend the background image sweep to retire obsolete single-tag runner builds by immutable ID.
- Keep directory retention on its existing schedule and make launcher selection and missing identity visible.

## Capabilities

### Modified Capabilities

- `image-retention`: Retention of runner version images and launcher reporting.

## Impact

Runner launcher, Quadlet generation, image sweep and version retention. No deployment or one-time cleanup is performed by this change.
