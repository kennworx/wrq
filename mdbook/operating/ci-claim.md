# Polling and idempotent claiming

The manager polls for waiting workflow jobs. A forge may offer an exact job handle or assign any job that matches a runner's labels. These two forms of claiming provide different evidence.

#### `ci.forge-claim`

Repeated observations of the same handle on the same forge must not launch a second attempt, even after restart.

#### `ci.forge-identity`

Identical handles on different named forges identify different jobs. After restart or reload, the manager must consult the original forge for each job's result.

#### `ci.poll-withdrawal`

Only a complete poll can withdraw a missing job, and only while it is queued. A failed, stale or partial poll cannot do so, even if Gitea's offset pages return the expected count.

#### `ci.poll-requeue`

A job withdrawn because it disappeared may requeue under its original ID, even after restart. An admitted or explicitly cancelled job cannot requeue this way.

#### `ci.intake-rollback`

If a job is withdrawn during pool reservation or the manager cannot save the intake, the manager must not retain a queued job or mark its handle as taken.

## When a runner receives a different job

**Runner labels do not identify a job.** A Gitea runner offering
`[wrq-ci, cpu-1, mem-2]` can receive an older job that requires only `wrq-ci`.
With the default sizing, that job needs 4 CPUs and 8 GiB, not the 1 CPU and
2 GiB requested by the job that prompted the launch.

#### `ci.gitea-head`

The manager refuses a Gitea launch that could take an older eligible queued job instead.

#### `ci.gitea-grant`

Before starting a Gitea runner, wrq requires enough CPU and memory for every matching label subset, including default sizes for omitted labels even if no such job is visible.

#### `ci.gitea-offer`

The one-job Gitea runner offers the target job's labels, not a union of candidates. A larger reservation must not add size labels to the offer.

#### `ci.gitea-registration`

After admission, the manager rechecks the queued job. By default it reuses a runner registration for the same named Gitea forge, repository, images and exact labels. It checks the repository's runner API for the same ID, name and labels and requires an enabled, non-ephemeral runner that isn't busy. Concurrent jobs get separate registrations. If no suitable registration is available, the manager registers another runner for that repository. An inconclusive API check stops the launch.

Every admission starts a **fresh container** running [`gitea-runner daemon --once`](https://docs.gitea.com/runner/reference/cli/#daemon) with capacity one. The daemon can claim one matching job in that repository, not necessarily the job that prompted the launch. The API token and repository registration token stay on the manager. Only the runner's `.runner` file goes to the selected host over the private start connection. No token appears in Compose.

The [runner credential stays valid](https://docs.gitea.com/runner/registration/#ephemeral-runners) after `--once` exits. Use trusted hosts and runner images. Set `reuse_registration = false` under `[forges.<name>]` to register an ephemeral runner for each job instead. Gitea then revokes its credential on assignment. Changing this setting does not revoke earlier registrations; remove unused ones in Gitea's repository runner settings.

#### `ci.gitea-claim`

Gitea claim verification reads the repository and `job_id` from the daemon's `task started` event on stderr and looks up that job's profile. A task ID, container name, stdout or runner exit code alone is not proof.

#### `ci.gitea-conflict`

Malformed or conflicting task-start records prevent claim verification. Without a verified claim, the original grant stays in place.

#### `ci.gitea-reconcile`

Reconciliation moves the grant to the actual Gitea job and size only after confirming the new CPU limit on the engine. A failed update or an acknowledgement without matching readback leaves the original reservation intact.

#### `ci.claim-transfer`

When a claim moves to a queued job, the ledger removes that job from the queue and frees only the excess CPU and memory. A claim larger than the reservation cannot replace it.

#### `ci.claim-conflict`

The ledger rejects a transfer to an already running job and refuses to transfer the same reservation twice.

#### `ci.claim-placement`

A transferred grant keeps its original pool and CPU set, including when the job started on lent CPUs.

#### `ci.gitea-withdrawal`

Idle withdrawal requires proof that the matching ephemeral runner can no longer claim work and has not done so. A deadline or `busy: false` alone does not permit deletion.

#### `ci.gitea-idle-exit`

After deletion, wrq treats the daemon's unregistered-runner exit as idle withdrawal only if the log is complete and contains no task start.

## Recovery and completion

#### `ci.runner-timeout`

The one-job runner gets the host's CI time cap. The separate wrq timeout adds the configured cleanup grace period before stopping a stuck runner.

#### `ci.restart-adoption`

After a manager restart, wrq adopts an already running one-job container and its task identity even if the forge still lists the handle as waiting.

#### `ci.host-loss`

Loss of contact with the host does not settle a claimed task on the forge.

#### `ci.refusal-evidence`

An exact-handle refusal requires a complete, uninterrupted runner report of no task. Missing log lines, a fetch fault or evidence of a started task rule it out.

#### `ci.no-task`

When the one-job runner reports no task, the manager cancels the local attempt without fetching a conclusion. An informational message alone does not prove that the forge released the task.

#### `ci.reservation-release`

The manager holds the reservation through local cleanup and releases it once cleanup is confirmed, including when a claim was refused.

#### `ci.forge-conclusion`

For a claimed task, the manager fetches its conclusion outside the scheduler loop. A missing, unreadable or still nonterminal result after bounded retries ends in `error`, not success inferred from runner exit.

#### `ci.replay-identity`

When replaying a cleaned one-job attempt, the manager reports `error` if the task ID is missing or the reported repository differs from the saved one.

#### `ci.gitea-result`

The manager accepts a Gitea conclusion only when the repository job and numeric runner ID match the admission, even after Gitea has removed an ephemeral runner. For a reusable registration the run ID and runner name must also match. The manager makes that registration available again only after confirming the terminal result and local cleanup, or after proof the attempt never started. A lost start reply, missing identity or uncertain result leaves it reserved; the manager does not delete it or hand it to another job.

#### `ci.attempt-failure`

A generic Gitea or GitLab failure must not replace a more specific local `oom` or `timeout` outcome.
