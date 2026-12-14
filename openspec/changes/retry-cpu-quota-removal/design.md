## Design

Keep the saved slice marker and leave the ended attempt uncleaned after a failed removal. The next cleanup pass retries after a per-attempt delay of 1 to 60 seconds. Restart resets the delay, not the pending cleanup. The helper verifies ownership before using `cgroup.kill` and stops the slice only when empty. The runner requests this only after attempt end and container removal.

With the socket unset, cleanup logs and retires the saved record without contacting the helper. The operator guide covers any remaining host slices.
