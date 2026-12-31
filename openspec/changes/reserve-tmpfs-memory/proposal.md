## Why

Throwaway test data can live on tmpfs to reduce disk writes, but the pages count against the job's cgroup. Without a reservation, tmpfs is either squeezed into the application's memory or left out of admission's demand.

## What Changes

- Require positive literal sizes for Compose tmpfs mounts of the services the job starts.
- Add the sum to the declared memory and use the total for admission and the runtime limit. Refuse a declaration over the applicable pool or exclusive memory cap rather than shrinking it; the tmpfs part counts only against usable host memory.
- Keep the full memory grant counted when admission uses history.

## Capabilities

### Modified Capabilities

- `container-runner`: reserve and limit memory for tmpfs alongside the job's declared memory.

## Impact

Container job submission, local and pool admission, and Compose runtime memory limits. No host configuration key or Compose mount rewrite. The external project's stack and disk-write measurement are separate from this change.
