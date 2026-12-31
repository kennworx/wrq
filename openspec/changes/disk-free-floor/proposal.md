## Why

On 2026-11-17 the job host's Podman volume filled and wrq's own runner crashed with `No space left on
device` ([#254](https://github.com/martynovs/wrq/issues/254)). The ended-job cleanup and the
Docker tests no longer leave data behind, but nothing stops a new job from starting on a volume
that is almost full.

## What Changes

- The host config has a `[disk]` table: `min_free` (default 50 GiB) and `min_free_percent`
  (default 10). The floor of a filesystem is the larger of the two.
- The runner reports the free space of the filesystem that holds its attempt directories, and of
  the Docker root when it can see it, in its `runner-info` reply.
- The ledger admits no new job, and the pool places none on the host, while a reported filesystem
  is under its floor. A queued job waits `disk space`. Running jobs are not touched.
- The Hosts page and `GET /api/hosts` show each filesystem's free space against its floor.
- The operator guide explains how to read the disk use and the floor.

## Capabilities

### Modified Capabilities

- `host-config`: the `[disk]` floor.
- `ledger`: no admission under the floor.
- `host-pool`: the runner reports free space; no placement under the floor.
- `web-queue`: the Hosts page shows free disk space.

## Impact

Host config (a new optional table), the `runner-info` reply (a new optional field, so no protocol
bump), `/api/hosts` (a new `disk` list). A per-job bound for a running check's scratch and
recovery data is not part of this change.
