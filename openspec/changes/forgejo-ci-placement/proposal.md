## Why

The poller and the one-job request are built (#63, steps 1 and 3a) but nothing runs them. Step 3b of #63 makes the coordinator poll Forgejo, remember each handle durably and queue a CI container job for each new one, so CI jobs obey the same placement and ledger rules as every other job.

## What Changes

- The coordinator polls the repositories in the host config at the configured interval, in a thread, and applies each result.
- Handles are recorded in the same snapshot as their jobs, so a repeated poll or a restart starts nothing new. A handle not seen waiting for ten minutes is forgotten.
- Each new handle becomes a queued container job (the one-job request of step 3a) with the CI priority, submitted to the ledger, or to the pool in pool mode. Its runner config is written when admission pins its CPUs, and it and the registration are copied into the container, which also gets the Docker socket.
- A poll problem is reported once per change, and polling continues.
- The `forgejo` host-config table gains `api_url`, the address the poll asks.

Nothing is registered on a real Forgejo, and the existing daemon runner is untouched.

## Capabilities

### New Capabilities

- `forgejo-ci-placement`: polling, durable deduplication and queuing of CI jobs.

### Modified Capabilities

- `host-config`: the `forgejo` table names the API address.

## Impact

`State` gains `ci_handles` and `Job` gains `ci`, both defaulted, so older snapshots still read. In a pool, CI jobs are pinned to the first host with a `forgejo` table. `registration_file` and `config_dir` are paths where wrq runs, and `docker_socket` is the daemon's socket path on its host.
