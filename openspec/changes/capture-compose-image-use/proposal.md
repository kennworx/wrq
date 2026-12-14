## Why

Issues #1810 and #1819 wire the combined runner's journal to ordinary no-build Compose creates and launches. Pre-pull tag observations cannot identify the image that Docker actually used.

## What changes

- Journal unknown scopes before Compose image use.
- Record exact post-pull backing IDs and time only for a complete owned create roster.
- Recheck the durable roster for authorized launches and record engine start times only for complete evidence. Cover reuse of the roster after the `Runner` reopens without changing combined-service recovery.
- Leave failed or unreceipted operations unknown. Do not change deletion, split runners, or build-input proof.

## Capabilities

- `image-retention`: exact Compose create and launch evidence.
