# Operating a pool

Provision new runners with [Bring up a job host](job-host-operator.md) before adding them to the pool.

Privileged services need per-service job-file consent and a chosen host whose
config has `allow_privileged = true`. Other hosts remain ineligible for that job;
submission is refused if no host permits it.

`wrq serve` combines the manager and runner on one host. For a pool, run a
separate runner on each host. Use the same host name in the pool file:

```
wrq runner --config /etc/wrq/host.toml --host build
```

Use a durable WRQ_ROOT and the same Docker socket mount as the combined service.
For an existing queue, see [Split a combined state](#split-a-combined-state).
The runner needs no HTTP port. `--timeout-cap` sets its maximum container timeout
in seconds (default 3600); `--archive-cap` limits compressed input bytes. Attempt
files, logs and declared outputs stay on that host. The runner observes attempts
even while disconnected from the manager.

On the designated manager, mount every host's existing config file and write
a pool file. Host-file paths are relative to the pool file.

## Admission by pool load

On a host with a `limit` tests pool, enable `[admit_by_load]` to let the
manager admit jobs based on measured load. It evaluates each pool on that
runner separately. It does not use host-wide CPU pressure or another runner's
load.

Runners with a tests pool sample CPU load once a second. Over QUIC or iroh,
the manager acknowledges each reading before the runner sends the next one.
This accounts for delays without comparing host clocks. A stalled stream
cannot refresh an old reading. On an exec connection the manager requests
a reading every second.

When the queue is idle, the manager can let a runner skip one reading in
three. Both averages on every CPU must stay below 5% and within half a
percentage point of the last report. A change to or from exact idle, a CPU
change or a lower admission or brake threshold keeps the normal cadence.
Skipping a reading never extends the five-second freshness limit.

### When a job can start

The same thresholds apply to a pool and to `wrq serve`:

| Setting | Default | Effect |
|---|---|---|
| `admit_below_load_pct` | 70% | Overbooking requires both the 10-second and 60-second load averages to be below this threshold. |
| `target_load_pct` | 85% | The job's declared CPUs must fit the room left under this target, except in an empty, idle pool. |
| `hold_pressure_pct` | 90% | The brake stops new tests-pool admissions when the 10-second average reaches this threshold. |
| `resume_pressure_pct` | 75% | The brake releases when the 10-second average is at or below this value and the 60-second average is below the hold threshold. |

An idle host can admit its first job before the first load reading. On an
active host, missing or expired readings block shared-pool admission.
The separate [full-capacity exception](scheduling.md#actual-room-by-pool-load)
requires no running members or uncertain inbound moves, fresh zero readings
for both windows and no brake.

### How to read available room

For a tests-only wait without lending, the queue can show the target, busy
CPUs, ramp reservations and staged borrower reservations. With lending and
CPU reservations, it shows the best eligible pool's measured room and any
separate blocker. This is a snapshot, not a predicted start time.

- **During startup**, a measured job reserves only the declared CPUs it is
  not yet using. A staged borrower past its ramp contributes only measured use.
- **While the load averages catch up**, admission adds measured use from new
  starts and inbound borrowers until both windows cover their entry. Incomplete
  or stale per-container samples keep the fallback reservation.
- **After reclaim**, the ramp does not restart. The settling window still
  starts at admission confirmation.

`[admit_by_load].start_confirm` defaults to `"2m"`. Set it to `"0s"` to
disable the start confirmation fence. Runners without the fence use the
ordinary start and host-loss rules.

### Why a smaller job waits

Priority normally determines which job starts first. Once the oldest eligible
general-side job has waited longer than `reserve_after` (default `"10m"`),
it takes precedence and reserves its declared CPUs in its preferred pool.
Age starts at submission or resume. Priority breaks age ties, then submission
order. Set `reserve_after = "0s"` to disable this reservation.

The reservation covers the first image check, but not a known image build
or retry. The queue says when that check is the only reason a job that fits
has not started.

- **If the job fits now**, another job may start in the other pool only if
  the first job still fits at grant confirmation and both jobs have enough
  memory and log space.
- **If neither pool has room yet**, later jobs must leave room for the first
  job in its preferred pool. The other pool remains available. A grant or
  withdrawal clears the reservation, and the next scan considers the remaining
  jobs.

For example, a target of 13.6 CPUs minus 5.8 busy CPUs leaves 7.8 CPUs.
The first job needs 8. A 4-CPU job would fit on its own, but starting it in
that pool would spend the reserved room. The queue reports:

```text
reserving: needs 8, best pool has 7.8 CPUs (tests pool)
```

### Which jobs can freeze

A host using load admission can freeze an opted-in job in an overbooked tests
pool. The runner must report the sample window age and identify the attempt's
runner instance. The job and Hosts views mark jobs that opted in.

- **Container jobs:** set `freeze = true` in the job file.
- **CI jobs:** add the bare `freeze-ready` label to the workflow job.
  For workflows that use `runs-on`, write `runs-on: [wrq-ci, cpu-4, mem-8, freeze-ready]`.

wrq uses the [forge](../reference/glossary.md#forge) setting `job_label` for routing.
If that label is `freeze-ready`, change it in the host config and workflows
first. Then add `freeze-ready` only to jobs that can tolerate a pause.
The old `freeze_ready` list in the forge table does not opt jobs in.

For runners that map labels to container images, wrq includes `freeze-ready`
in the default labels. A custom registration must also offer
`freeze-ready:docker://<job_image>` before a workflow requests it.

Set `freeze_cap` in `[forges.<name>]` to limit the cumulative time a CI attempt
spends frozen (default `"2m"`). Once wrq observes that the attempt has reached
the cap, it requests a thaw. The pause can last longer while observation or
thaw is pending. The forge's timeout keeps running.

#### `cluster.host-load-hold`

A load hold survives a `host lost` outcome until the original runner instance
reports cleanup or proves the attempt is absent on recovery. A replacement
with the same host name cannot release the hold.

### Lending idle CPUs

Enable `lend_tla_as_pool = true` at the top level of a host's `host.toml` to lend
its idle TLA CPUs. The switch defaults to off. The tests pool is always on and
uses `[cpus] general` with hard CPU quotas. Each eligible pool uses its own load and brake. A lent fit by
declaration takes precedence over overbooking tests; tests wins a tie. CPUs are never lent across
hosts. Set `lend_ci_as_pool = true` to let CI jobs borrow idle CPUs on their own host.

When a TLA or Quint job needs lent IDs to start or thaw, the manager waits
for that host's runner to confirm that it moved the borrowers back to the tests
pool. The borrowers keep running. A model job on a different host neither
moves nor waits for those borrowers, even if the CPU numbers match.

## Configure the pool

In `pool.toml`, give each runner its own name, Docker context and host config:

```toml
# Thousandths of capacity; 100 means ten percentage points.
volume_margin = 100

[[hosts]]
name = "build"
context = "build"
platform = "linux/amd64"
kinds = ["container", "tla", "quint"]
config = "build.toml"

[[hosts]]
name = "small"
context = "small"
platform = "linux/arm64"
kinds = ["container"]
config = "small.toml"
```

A pool host entry can add an `accept` table, for example:

```toml
# Within the selected [[hosts]] entry in pool.toml, not in host.toml.
[hosts.accept]
projects = ["owner/repo"]
jobs = ["gate", "lint"]
kinds = ["container"]
repositories = ["owner/repo"]
actors = ["maintainer"]
branches = ["main"]
events = ["push"]
```

Each specified list requires an exact match to one of its values. All applicable
lists must match; an omitted list adds no restriction, while an empty list permits
no values. The last four lists apply only to CI jobs from a forge.

A branch rule requires a verified branch. For example, a push event can
establish the branch from the run's recorded payload. A shortened display
ref is not enough: a tag can have the same name. Events without a verified
branch cannot match a branch rule.

Repository matching uses the polling identity until
a successful forge API repository lookup. The project remains the intake project
(e.g. `repo-<id>` in instance scope); use `repositories` to match the resolved name.
Job names and actors must be known to match their lists; a default CI job name,
owner label, commit author or workflow label does not establish permission.
The policy adds to the host's existing
kind, platform, pin and privilege rules; it does not replace them.

Jobs can queue before forge metadata arrives. Jobs with no accepting host stay
queued; `wrq status` identifies the refusing rule per host. Restart the manager
to apply a pool-file change; it applies to placement, not to running attempts.
For queued runs saved before branch verification, the manager checks the
forge API again. A direct job's temporary image-readiness pin is released if that
host's new accept list refuses it, so the job can wait for images on another host.
Model checkpoint and forge job pins do not move.

Add `hosts.accept` only to the pool file, not to `host.toml`. The active
manager and every eligible fallback build must understand it. Remove it
before rolling back to a build that predates support.

Start `wrq coordinate --pool /etc/wrq/pool.toml` with a separate durable WRQ_ROOT.
All service modes take the same exclusive state-directory lock, so a runner and
manager cannot accidentally write the same attempts or cached snapshots.
Clients keep using their `context` (`wrq config set context NAME`) for that designated manager and its
`wrq-runner` container.

<!-- crates/wrq-manager/src/runner_transport.rs: Remote::call -->
For a Docker-context pool the manager calls runners via
`docker --context HOST exec -i CONTAINER wrq vm VERB`, not via HTTP.
For outbound QUIC connections see [Manager and runner setup](mgr-and-runners.md).
For remote Docker hosts, configure SSH-backed Docker
contexts and make their SSH credentials available to the manager. Each
runner still uses its own local Docker. Its `--host` must match the pool entry's
name. An optional `container` entry defaults to `wrq-runner` and allows distinct
runner containers on one test daemon. A client reaching such a runner directly
sets `WRQ_RUNNER_CONTAINER` to the same name.

The manager commits each reservation before sending the content-addressed
archive. Legacy starts send it with `runner-start`; leased placements send it
with `runner-placement-prepare` (see [Placement leases and independent expiry](#placement-leases-and-independent-expiry)).
Both use the same Docker exec transport. Repeated requests return the saved
attempt. Manager restart observes committed admissions without starting
another attempt. Do not remove configured hosts from a saved pool; their
reservations and history still name them.

### Split a combined state

`split-state` changes the layout, not the database format. The snapshot
must already use schema 23 and compatible runner and metric stores. For
older state, follow [Switching from an older database format](#switching-from-an-older-database-format)
instead. A fresh installation does not import the old queue.

1. Hold the combined queue (`wrq queue hold --reason 'state split'`) and fence intake and controls.
   Let in-flight starts, version work and CI jobs finish before stopping the combined service.
   A restart closes the CI filtering sockets. Leave Docker and ordinary running containers in place.
   Capture the stopped writer's state with its SQLite sidecars. Never copy live databases.
2. Keep the original host name, CPU layout and host config in the new pool. On Linux (GNU `cp` and
   `sync`), run on the Manager-provided read-only snapshot:

   ```sh
   wrq split-state /mnt/combined-snapshot /srv/wrq-split --pool /etc/wrq/pool.toml --host build
   ```

   The output must not exist. Require success and `READY`; if preparation fails, discard the
   incomplete output and retry from the unchanged snapshot. Compare job/history/sample counts and queued ids.
3. Keep the runner's original Docker daemon and state-volume binding: copying `runner/` elsewhere
   cannot redirect existing bind mounts. At cutover reuse the live attempt storage where Docker
   already holds those mounts; preserve the input snapshot separately. Mount
   `/srv/wrq-split/coordinator` as the manager's `WRQ_ROOT`. Start the standalone
   runner before the pool manager, never alongside
   the combined service. Verify the original labelled attempts and reservations; then release the hold and restore intake.

If image fencing is configured, disable automated and manual image pruning and unset `WRQ_IMAGE_FENCE_DIR`
on the manager and runners until imported jobs finish. The split manager refuses to open if
fencing would strand imported jobs without reservations. Restore the setting before resuming pruning.

**Rollback:** Before either split service starts, discard the outputs and restart the combined service
on its original state. After split services write or settle work, recover the split layout; the old
snapshot does not contain those writes. Keep the snapshot intact.

### Mixed platforms

Declare compatibility in each container job in a mixed-platform pool:

```toml
[jobs.gate]
kind = "container"
platforms = ["linux/amd64", "linux/arm64"]
cpus = 4
memory = "8g"
timeout = "45m"
compose = "docker.compose/ci.yml"
service = "job"
```

The list is the submitter's promise covering its source build, base images and
sidecars. Placement does no registry inspection. Without a list, a pool sharing
one platform accepts existing jobs unchanged. CPU and memory demand include all
sidecars. Load is the greater of reserved CPU and usable-memory fractions; a host
holding all declared persistent volumes is preferred within `volume_margin` of
the least loaded host. Volumes are identified by source project, worktree and
Compose key. Pool capacity comes from each host's normal CPU/memory/size file.

The HTTP hosts/ledger views report every host and its reservations. For the
existing log API, the manager holds disposable snapshots of runner logs;
the runner remains their owner.

### Lost contact and checkpoint recovery

<!-- crates/wrq-core/src/host_contact.rs: ContactPolicy, job_contact;
     crates/wrq-manager/src/pool_contact.rs: host_answered, contact_tick;
     crates/wrq-cli/tests/pool.rs: lost_contact -->
#### `cluster.host-answer`

Only a reply attributable to the requested host counts as contact. Its own
error reply counts, but a transport timeout or a report of stalled engine
polling does not.

The manager normally requests inventory every five seconds. While the pool is
idle, connected runners can signal starts, exits, completed maintenance and
image sweeps, and changes in engine responsiveness. These signals prompt a
refresh but do not count as contact.

With notifications, the manager still checks for external changes, such as a
manually removed volume, at least every 15 seconds. Shorter `silent_after`
settings shorten that interval in five-second steps. When work arrives, the
manager refreshes any deferred inventory before placing jobs on that host.
A standalone runner still samples CPU load every second. While idle it waits
for work, a shutdown signal or the next maintenance or engine health check.
It does not need a repeating shutdown timer.

#### `cluster.host-silence`

After `[contact] silent_after` without contact (default `30s`), the manager
stops placing jobs on the silent host. After another `down_after` (default
`2m`) it marks the host down. Eligible queued jobs can run elsewhere.

#### `cluster.host-grace`

Unleased running jobs show `lost contact` and keep their reservations for
`lost_grace` (default `10m`) from silence, not from the later down transition.
Restarting the manager renews the grace period for jobs still out of contact.

See [Host loss and recovery](state-and-restarts.md#host-loss-and-recovery)
for the ordering of replies and expiry. Resubmit a job that ends `error: host lost`
on this path; `rerun_on_loss` applies only to fenced attempts.

#### `cluster.host-cpu-hold`

TLA CPUs an attempt may still occupy or acquire stay reserved on the lost host,
even after grace expiry or manager restart. They become reusable only when
the owning runner proves cleanup or confirms that the closed intake epoch never
started the attempt.

TLA execution uses the shared expansion and supervisor, and
resubmissions return to the recorded host with a new attempt identity. Configure
the same pinned checker image and advertised engine identities on TLA-capable
hosts; submission policy comes from the first such host in name order.

`wrq tla resume ID` checks the checkpoint through the recorded host's runner and
queues the fresh attempt first on that host. A checkpoint on the manager or
another runner cannot satisfy that check. Running jobs retain their reservations;
resume still obeys the host's CPU, memory and lending rules. Kept checkpoints
and their input archives survive log expiration, maintenance before observation
and restart.

The manager periodically sends each runner the checkpoint references still
owned by jobs on that host, including active attempt identities awaiting
observation. A runner keeps a newly accepted identity until the manager explicitly
retires that identity after final observation. Older snapshots cannot retire a start
they predate. Retirement permits pruning even if historical facts name a checkpoint.
Finished attempts without a checkpoint follow ordinary retention independently.
A resumed job that succeeds or a paused job that is
cancelled retires the old reference, so later maintenance can prune its checkpoint
and input archive. Paused jobs continue to receive runner-side log expiration;
their final paused outcome and checkpoint remain available through the manager.

## Placement leases and independent expiry

The example [`wrq-watchdog.container`](https://github.com/martynovs/wrq/blob/main/examples/job-host/wrq-watchdog.container)
runs `wrqd watchdog` as a separate Podman Quadlet container service. It must not stop or
restart with `wrqd runner`: runner restarts deliberately leave sibling job
containers running.

- Install the Quadlet unit under `~/.config/containers/systemd/wrq-watchdog.container`,
  mounting the same local Podman socket and `wrq-state` volume (or private `placement-expiry`
  directory) that `wrq-runner` uses. Use one directory/volume per runner; it must not be writable
  by jobs.
- On a **new host**, start the runner first. Bind its private lease directory
  once, before enabling the watchdog. For an upgrade, first drain all leased
  attempts and preparations and confirm that the original state volume is
  mounted. If it already has a binding, leave it in place.

  ```sh
  podman exec wrq-runner sh -ec '
    cd /var/lib/wrq
    test -s attempts/runner-id
    umask 077
    mkdir -p placement-expiry
    set -C
    cat attempts/runner-id > placement-expiry/runner-id
  '
  ```

  Never run this as a startup hook. After a disk rebuild, restore the **entire
  original lease directory**, not just `runner-id`. Copying the ID alone
  hides outstanding grants. If the records are lost, keep the host out of
  service until you have stopped and verified the old containers.
- From the engine-owning user account, use `systemctl --user daemon-reload`
  and `systemctl --user enable --now wrq-watchdog.service`.
  Ensure the user service manager stays up when the operator logs out. Check
  the unit journal for expiry faults. Stage without adding any entries by hand.

#### `cluster.placement-readiness`

A runner can advertise settlement support and launch leased work only while the
continuous enforcer holds its `settlement-ready` lock, the runner instance
in that marker matches the runner's own ID and both processes see the same
absolute engine storage root (`DockerRootDir`, Podman's graph root).
The enforcer reads `placement-expiry/runner-id` at startup. A missing or
malformed ID prevents publication; another runner's ID cannot authorize
a grant, renewal or launch.

Use distinct storage
roots for separate engines on the host; do not pair endpoints in namespaces that
report the same path for different stores.

If the enforcer cannot publish readiness at startup, it still scans
for expiry; check the journal and restart it after fixing the fault. A dead
enforcer's readiness file is not enough. Both processes must see the same
local filesystem and its advisory locks. Use an engine endpoint that stays
bound to that engine while placements are live. Upgrade the independent enforcer
before using settlement, and run only one enforcer per directory. Drain leased
attempts and their preparations before rolling back either service.

### Which jobs use a lease

#### `cluster.placement-eligibility`

For an eligible container job's first attempt, the manager uses a lease only
when the runner advertises preparation, launch authorization and settlement.
If support disappears after selection, the manager never retries that placement
as a legacy start.

Jobs with declared outputs, configured scratch,
prepared images or an image reservation, freeze-ready jobs, the declared-image tools path,
forge CI jobs, TLA and Quint checks, and runner version builds keep the legacy path.
Local execution without a pool does not use placement leases. The 600-second output copy limit and
scratch directory deletion do not fit the bounded settlement path. Freeze-ready jobs
retain their active-time timeout.

#### `cluster.placement-inputs`

The manager selects leased preparation only for recognized Compose inputs
using ordinary service images with the default, `missing`, `if_not_present`
or `never` pull policy.

Image-backed mounts, models, providers, refresh policies, explicit platforms,
builds and external Compose definitions use legacy start. So do projects
declaring external volumes or networks, configs or secrets.

#### `cluster.placement-preflight`

Before creating containers, the runner refuses a resolved Compose project
that requires builds, image-backed mounts, models, providers or registry pulls
during create. It does not rewrite those settings to force eligibility.

### Preparation and launch

#### `cluster.placement-prepare`

The runner resolves Compose and pulls missing images before create. It saves
the created containers without starting them or spending execution lease time
or job runtime. Repeating preparation after restart returns the saved attempt.

#### `cluster.placement-create`

A failed pull can be cleaned up on the same boot. Once create is in flight,
a lost reply requires proof that create has settled before the runner can
declare cleanup complete.

#### `cluster.placement-launch`

The manager saves the execution grant before sending launch authorization.
After a lost reply or restart it can observe the preparation or resend the
same grant without starting the containers twice.

#### `cluster.placement-abandon`

The runner removes an abandoned preparation without starting it when its
20-minute window expires. The manager keeps the reservation until the
selected runner confirms cleanup.

### Renewal and settlement

#### `cluster.placement-renewal`

The manager saves each deadline before sending it. By default it renews
every 15 seconds for up to 60 seconds from issue. Renewals stop at timeout;
the last deadline can extend at most 30 seconds past timeout for normal stop.

#### `cluster.placement-settlement`

Before expiry the runner can seal the execution lease only after verifying
on the same engine that every owned container is absent or stopped with
restart disabled. The separate 75-second settlement grant cannot authorize execution.

Allow up to 30 seconds for log capture, 30 seconds for cleanup engine calls
and 15 seconds for report delivery including clock error.

#### `cluster.placement-retain`

During settlement the watchdog leaves verified stopped containers in place
until the grant expires or verification fails. Once the runner removes them
after saving logs and the terminal snapshot, proof of absence does not shorten
the report window.

#### `cluster.placement-report`

The manager accepts a settlement outcome only for the placed attempt after
verified stop and cleanup, within the grant's report window allowing five
seconds for clock error. A cleanup-in-progress report does not settle the job.

Keep both clocks nondecreasing and within five seconds of each other across restarts.

### Expiry and reruns

By default, [placement take-back](mgr-and-runners.md#fenced-placement-leases-and-host-loss)
ends the job `error: host lost`. Set `rerun_on_loss = true` in the job file
only if repeating work whose outcome was not reported in time is acceptable.

#### `cluster.placement-successor`

On an opted-in loss below the limit, the manager restores the original queue
position, priority and job ID with a fresh attempt ID. A report for the old
attempt cannot finish the successor.

#### `cluster.placement-successor-runner`

A successor waits for an eligible runner that advertises fenced successor
support. It never uses legacy start. Other non-initial attempts do not use
placement leases.

#### `cluster.placement-loss-limit`

The loss that reaches `max_losses` ends the job as `host lost` even with
`rerun_on_loss`. The default is three losses including the initial attempt;
`1` disables reruns.

#### `cluster.placement-cleanup`

The old host takes no new placements until its runner proves cleanup.
A late cleanup reply releases the reservation without changing the outcome.

Upgrade runners first, then the manager. Older or unready runners keep the
legacy `lost_grace` path for initial attempts. Expiry does not shorten log
retention for a clean settlement the manager already accepted.

The optional `[placement_lease]` table in `pool.toml` defaults to `lease = "60s"`,
`renew = "15s"`, `grace = "90s"` and `max_losses = 3`.

#### `cluster.placement-timing`

An explicit lease must exceed the 30-second transport idle timeout and be
shorter than every host's `lost_grace`. Renewal must be positive and leave
30 seconds for stop. Grace must be at least 90 seconds and at least 30 seconds
longer than the lease.

This leaves 20 seconds beyond the lease, five-second clock error and
five-second stop bound. Without the table, hosts whose `lost_grace` is 60 seconds or less use the legacy
path. No `host.toml` change is needed. Do not submit lease requests manually.

Before rolling back the manager, hold admission, let preparations and leased
attempts settle, withdraw any queued fenced successors, and verify that their old
CPU and load holds have cleared. A build that predates lease support cannot
interpret the journal even if the optional table was never present. Remove any
unsupported options from the pool file before loading it with an older build.

#### `cluster.placement-expiry`

The watchdog rechecks the deadline before sealing an expired lease. Without
a valid settlement grant it force-removes the attempt's containers even if the
runner is down, leaving other runners' containers alone.

On Linux the watchdog checks the lease directory at startup and every 200 ms
while leases are present. When it finds no leases, it checks for filesystem
notifications and directory changes on the same schedule and scans at least
once a second. If notifications are unavailable, it scans every 200 ms.

#### `cluster.placement-stop-proof`

Only a fresh listing on the same engine showing no containers with the
runner, host and attempt labels proves removal. The watchdog records the
verification time and retries a sealed lease if proof fails.

A command exit, timeout or failed listing is not proof. A late stop is not a
timely one. The five-second bound assumes a functioning local engine, durable
state and a scheduled enforcer; verify it on each target before enabling leases.

## Mgr identity and trusted peers

Add `[mgr]` and `[[peers]]` only after the fallback build accepts both keys.
Old pool files without them
need no change. See [Peer sites](peer-sites.md) for what the peer link exchanges.

The optional top-level `[mgr]` table names a `key_file`. A relative path
is relative to the pool file; choose an existing, owner-controlled directory on
a durable writable mount outside job worktrees.

#### `cluster.manager-key`

The manager creates a private mode-0600 key file on first use and reuses the
installed identity. It refuses a non-private key file rather than replacing it.

Keep it private and back it up securely:
losing it changes the public identity. Run `wrq mgr id --pool /etc/wrq/pool.toml`
where the file is readable to print only the existing public key.

#### `cluster.peer-config`

The manager rejects malformed or duplicate peer public keys and invalid
accept rules. With no `[[peers]]` entries, the allowlist is empty.

Each top-level `[[peers]]` entry describes one trusted peer: its display `name`,
public `id`, explicit `accept` table (the same rules as a pool host), positive
`max_cpus`, `max_memory` (e.g. `8GiB`), and supported `kinds`.

## Forge CI

Give each [forge](../reference/glossary.md#forge) a local name in the host config.
In `[forges.<name>]`, `kind`
selects the integration and `job_label` selects the jobs meant for wrq.
Keep polling credentials on the manager. The manager polls for waiting jobs
and admits them through the same ledger as other work.

Use the Hosts page to check polling status without exposing credential paths.
Job detail shows the forge name when known. With several forges configured,
Hosts and job lists label CI jobs by forge, and Stats groups finished jobs by
forge. An `accept.repositories` refusal names both the forge and repository,
but the rule matches only the repository string.

### Configure a forge

The required credentials and runner settings depend on the forge kind.
For example, this GitHub Actions configuration polls one repository and
uses a single-use runner. Replace the repository and token path with your own values.

```toml
[forges.cloud]
kind = "github"
repositories = ["example-org/example-repo"]
token_file = "/path/to/github-token"
job_label = "wrq-ci"
image = "ghcr.io/actions/actions-runner:latest"
```

Check the local config without registering a runner or changing the pool:

```sh
wrq github check --config host.toml --forge cloud
```

`--forge` selects the local name and is required when the file contains
several GitHub entries. The check supports `repositories` and `organization`
discovery with a mode-0600 `token_file`. It uses the client's system TLS
trust store, not `ca_file`, and does not support App credentials.

The configured runner image is protected if present but is not required for
startup or version-image recording. Before enabling launches, review
[how GitHub assigns a waiting job to a runner](github-ci-launch-and-claim.md).

### Use webhooks for job discovery

A [forge webhook](../reference/glossary.md#forge-webhook) lets the manager check
for new work promptly without polling every few seconds. Keep the existing
`poll_interval` until you have tested delivery.

1. Choose a separate random secret for each forge. Do not reuse the API token.
   Mount the secret as a mode-`0600` file in the manager's state directory at
   `webhooks/<name>`, for example `webhooks/cloud` for `[forges.cloud]`.
   Use letters, digits, hyphens, underscores or dots in the name, without a leading dot.
2. Forward only `POST /hooks/forges/cloud` over HTTPS to the manager. Preserve the
   request body and signature headers. Do not expose the rest of the manager
   listener. For a private manager, use a trusted relay or keep polling.
3. Register the URL and the same secret with the forge. Subscribe to job events
   (for example `workflow_job` on GitHub), including new attempts and cancellations.
   Send a test delivery, then queue a real job to confirm discovery.
4. Set `poll_interval = "2m"` in the forge table and reload the manager. A missed
   notification can delay discovery until the next poll. Choose a shorter interval
   if two minutes is too long.

The endpoint accepts bodies up to 1 MiB. It verifies `X-Hub-Signature-256` for
GitHub, `X-Gitea-Signature` or `X-Forgejo-Signature` for the corresponding
integration, and `X-Gitlab-Token` for GitLab. An unknown name, missing secret
or invalid proof returns `403`. Replace the secret file to rotate it.

`202` means the manager accepted the notification, not that it admitted a job.
It checks the forge API and applies the usual [routing rules](supported-forges.md#cirouting-label).
A delivery cannot bypass a rate limit or a queue hold.

### Place jobs with a runner registration

These steps apply only to integrations that use a stored runner registration,
not to the single-use GitHub configuration above. For file-based registrations,
the manager uses the first host in host-name order configured for that
integration. It polls the named entries even if that host is unavailable.

By default, jobs stay on that host. Mount `token_file` and `registration_file`
on the manager and mount `registration_file` at the same path on the runner.

To use other eligible hosts on the same platform:

1. Upgrade the manager, runners and their fallback builds before adding
   `registration_secret = "ci-card"` to the manager's copy of the forge table.
   The manager still needs `token_file`, but not the registration itself.
   No runner `host.toml` change is needed.
2. Install the registration on each eligible runner as `/run/secrets/ci-card`
   with mode `0600`. If `WRQ_RUNNER_SECRETS_DIR` is set, use that directory
   instead. Secret names accept only ASCII letters, digits, `-` and `_`.
   The start request carries the name, not the credential or its path.
3. Check the mount as the runner user inside each runner container, without
   printing its contents:

   ```sh
   card="${WRQ_RUNNER_SECRETS_DIR:-/run/secrets}/ci-card"
   test -f "$card" && test -r "$card" && test "$(stat -Lc '%a' -- "$card")" = 600
   ```

4. Run a small workflow and confirm that it starts and reports a result.
   A file check cannot prove the forge accepts the registration. A missing
   or unreadable secret prevents launch and the error names the secret.

A configured `ca_file` or non-default `docker_socket` still pins the job to
the settings host. Otherwise make sure `/var/run/docker.sock`, the image
and the network are available on every eligible runner.

### Change or roll back a forge configuration

Before changing the config format, check that the manager, runners and their
fallback builds accept it. Hold admission, let active CI jobs finish and
save the ledger and `host.toml` together in a
[stopped-service backup](runner-maintenance.md#stopped-runner-backup-and-manual-rollback).

To roll back, stop the services that read the config. Restore the matching
config and registration mounts before restarting the old builds. If the
older manager cannot read the current ledger, restore the matching ledger
from the same backup. Follow the [pool restart order](#upgrades-and-config-changes).

## Upgrades and config changes

The pool uses **service restarts**, not live switching. Do not use `wrq reload`,
SIGHUP, or `just runner-deploy` for a pool service.

Remove `WRQ_HTTP_LOG_CACHE_MAX_AGE_SECS` from the manager environment, including
service overrides. Its presence prevents startup. To override the seven-day
default, set `WRQ_HTTP_LOG_CACHE_MAX_AGE` to a positive duration such as `1d`.

### Switching from an older database format

**Schema 23 requires a fresh ledger for both combined services and pools.**
It adds columns for the GitHub KVM image and each job's device access.
Neither `just runner-deploy` nor `wrq split-state` converts an older ledger.
A new queue has no history, reservations, holds or checkpoints from the
previous installation. If you need that state, keep the old deployment.

1. Stop submissions and forge polling. Finish or cancel all work, including
   held and paused jobs. Confirm every runner has finished cleanup and there
   are no unresolved reservations. Hold the queue and stop all services.
2. Keep the stopped manager and runner state directories, database sidecars,
   configurations and matching binaries together for rollback. Use empty
   state directories and fresh databases for the new installation. Do not
   mix old ledgers, metrics or attempt records with new stores.
3. Start the combined service, or the new pool runners and manager, with
   intake still closed. Confirm the expected hosts, empty queue and schema,
   then submit and inspect a test
   job before reopening intake. To roll back, stop the new services first.
   Restoring the previous installation does not replay any new work.

### Restarting with compatible databases

Use the following order for an upgrade involving both services, or skip the
service that has not changed. The restart guard requires protocol 6.
A guarded runner restart requires a manager reachable by Docker exec from
that runner's host. For the first guarded rollout, use a manager build that
supports `pool-runner-address`. If the manager runs directly on its host,
move it into a container in step 2 before restarting any runner.

**Fenced successor rollout exception:** Follow steps 1 → 3 → 2, then verify and
release the hold as below. Upgrade every pool runner before upgrading the
manager to enable fenced successors. If the existing manager is not
yet reachable through Docker exec, move it into a container on a compatible
pre-successor build as a separate prerequisite before this rollout.

1. **Prepare and hold admission.** Stage the builds and configs on their own hosts.
   Make sure the new manager can talk to both the old and new runners, and
   check that fallback builds can read the resulting durable state and configs.
   If mixed versions are not supported, drain the pool first and keep admission
   held until every host is on compatible builds. For checker-pin changes also
   follow the [pin cutover procedure](job-host-operator.md#deploy-to-one-host-at-a-time).

   Point the client at the pool manager. Run
   `wrq queue hold --reason 'pool upgrade'` and `wrq queue status`; confirm a
   manual hold, not a time-limited deploy hold. This stops admission across the
   pool, not submissions or running jobs. Record the hold and do not release it
   or change the pool topology during the rollout.
2. **Restart the manager.** Do this before step 3 except for the fenced
   successor rollout above. Stop `wrq coordinate`, install the new
   executable or image and start it against the existing manager
   `WRQ_ROOT` and intended pool file.

   For a move from a native process, stop
   the old service and disable its automatic restart. Use the manager
   image's `wrq` entrypoint with `coordinate --pool /path/to/pool.toml`. Bind the existing
   manager state directory read-write at its original absolute path and
   set `WRQ_ROOT` to that path; do not create a new ledger. Mount the pool file,
   host configs, and forge credentials at their existing paths, and make
   the manager's Docker contexts and SSH credentials available inside the
   container. If a context uses a local engine socket, mount that socket too.

   Preserve the HTTP bind and published endpoint. On each runner host, configure
   a Docker context that reaches the manager's container; check it with
   `docker --context COORDINATOR_CONTEXT exec COORDINATOR_CONTAINER wrq version`.
   Keep the native process stopped, and confirm the original hold and queue
   before proceeding.

   This restart also picks up edits to the host
   files the manager reads. Do not replace any runner or stop Docker
   in this step. The durable queue, hold, reservations and history survive;
   running jobs keep executing and their runners keep observing them. Clients
   may temporarily lose control requests, status and live logs. The replacement
   observes the committed attempts instead of sending their starts again.

   Verify `wrq version --runner --long`, the original hold, and the Hosts view
   before proceeding. If something fails, stop the rollout with admission held;
   restart the previous build only if it can read the current state and config.
3. **Restart runners one host at a time.** On each host, wait for active CI
   jobs to finish. On each Podman host, as the account owning its
   Quadlet, stage the new `Image=` or executable and
   any local host config, then run `systemctl --user daemon-reload` if the unit
   changed. Keep the same host name, mounts, runner `WRQ_ROOT` and Docker
   engine. For a manager reachable through Docker exec as above, use:

   ```sh
   WRQ_RUNNER_CONTAINER=wrq-runner just runner-restart manager-context manager-container
   ```

   The two arguments name the manager's Docker context (on this machine)
   and container. The environment variable names the **local runner**; set
   `WRQ_CI_SOCKET` if its local Podman socket is non-default. The guard checks
   that the named manager's pool actually addresses this Quadlet container,
   takes or reuses the manager's manual hold, and checks for single-job CI
   runners that are starting, running or stopping. It also checks for live
   local containers for those jobs even if the manager no longer lists them.

   On refusal, leave the hold in place, let the jobs finish and retry. Do not
   bypass the guard: restarting the runner closes its filtering socket and
   interrupts active CI container streams. Restarting only the manager
   does not close that socket.

   Ordinary job containers, attempt files, logs and checkpoints stay on the
   host. The new runner adopts surviving containers by label, not by launching
   another job. Status, log relay and runner-side controls may lag while the
   runner is away. A silent or down host does not receive placements and
   rejoins automatically when it answers. Finish within the contact grace for
   unleased jobs. For leased jobs, keep the independent enforcer running and
   restore renewal before the currently held deadline, not the manager's
   later take-back deadline. If you cannot guarantee that window, let leased
   jobs finish before restarting. A job ended as `host lost` is not revived.

   Before moving to the next host, confirm the guard reports readiness: the
   replacement must answer with its original runner identity through the
   manager's configured address and protocol. Check the intended build with
   `docker --context HOST exec RUNNER_CONTAINER wrq version --long`, and verify
   the loaded config and that this host is up in the manager's Hosts view.
4. **Release admission.** The guard never releases the hold, even on failure.
   Once every affected service is verified and all required hosts are up, use
   `wrq queue release` against the same manager. Confirm new jobs can be placed.

Stage the lending rollout: before adding `lend_tla_as_pool` to a `host.toml`,
make sure both the manager and that host's runner support pool lending and
that any fallback binary which may read the file already understands the key.
A fallback to a manager that still refuses lending in a pool requires a
compatible config and ledger. Never discard an unresolved reservation to
make a rollback possible.
