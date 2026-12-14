## Why

A prepared build can consume images before (or without) Compose. Advisory tag observations and the build output cannot prove the identities of its inputs ([#1831](https://git.pve.local/sergey/wrq/issues/1831)).

## What changes

- Journal unknown image use once per new combined-runner prepared build generation.
- Settle known gaps without recording exact inputs. Leave ambiguous gaps pending.
- Leave split runners, engine execution and image sweep policy unchanged.

## Capabilities

- `image-retention`: unknown use during prepared builds.
