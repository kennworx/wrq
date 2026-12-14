## Context

Admission pins CPU ids after the request exists, so the config is written in `start_job`, which both the combined service and the pool's runner call after admission. wrq runs in its own container beside the Docker daemon, so a path in its filesystem names a different file on the daemon's host: the config and the registration are therefore copied into the created container (`docker cp`, as TLA inputs are) and not bind-mounted. Only the Docker socket, which the runner needs to create the workflow's containers, is a host path.

## Decisions

- The poll runs in a thread so a slow Forgejo never stalls the queue; its result is applied on the service loop, the only writer of state.
- `poll_all` asks each repository for all its waiting handles; the coordinator, not the poller, decides which are new, because it also needs the ones already known to refresh when they were last seen.
- A job id is `ci-` and 32 hex digits of a digest of the handle. A handle forgotten and then seen again is recorded again but its job exists, so it does not run twice.
- A handle refused or a job the ledger refuses is not recorded, so the next poll tries again; the problem is printed only when its text changes.
- The tree of a CI job holds only its compose file, built in memory and stored like any uploaded archive, so retention and runner shipping need no special case.
- The profile is the default (4 CPUs, 8 GiB) until size labels are read (#64). A host that can never fit it refuses the job with the ledger's usual error.
- The forget grace is a fixed ten minutes, not configuration.
- In a pool, the request freezes one host's image, paths, socket and cap, so CI jobs are pinned to the first host with a `forgejo` table (and its platform, which also lets a mixed-platform pool place them). Polling the repositories of several hosts is not supported.
- The registration is checked (regular, mode 600, not read) on the host that starts the job, and an existing config file is narrowed to 600 before it is written.
- The one-job runs as the container's root. The runner image's user 1000 cannot read the mode-600 files `docker cp` leaves owned by the wrq process, nor use a daemon socket owned by root; matching uids and groups to the host would make the files and the socket depend on the host's ids. Holding the socket already gives the daemon's power, and under a rootless daemon that root is the unprivileged host user.
