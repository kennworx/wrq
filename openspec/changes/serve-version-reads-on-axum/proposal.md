## Why

Move the two read-only client version operations to the opt-in listener as the next step in #1743 (#1798), without changing the existing client contract or deployment routing.

## What changes

- Add the generated `version` and `versions` mounts alongside replay.
- Use the same read implementations as the legacy listener, with bounded blocking work on the private listener.
- Leave every other operation and the legacy listener unchanged.

## Impact

- Affected capability: `client`.
- Affected code: coordinator listener and generated HTTP adapter; no change to TypeSpec or generated files.
