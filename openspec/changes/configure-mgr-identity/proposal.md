## Why

The coordinator needs a stable mgr identity and an explicit list of trusted peers before peer connections can be added (#1367).

## What Changes

- Parse optional mgr and peer entries in the coordinator pool configuration.
- Create a private identity key on first startup and expose only its public key through `wrq mgr id`.
- Reuse the existing accept policy for peer entries; do not connect to peers or offer jobs.
