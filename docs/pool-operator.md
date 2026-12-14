# Operating a pool

Provision new runners with [Bring up a job host](job-host-operator.md) before adding them to the pool.

Privileged services need per-service job-file consent and a chosen host whose
config has `allow_privileged = true`. Other hosts remain ineligible for that job;
submission is refused if no host permits it.

The existing `wrq serve --config host.toml --host pve` combines coordinator and
runner for one host. Its commands and [pve instructions](pve-operator.md) remain
valid. To use a pool, run a local execution service on every host instead:

```
wrq runner --config /etc/wrq/host.toml --host pve
```

Use a durable WRQ_ROOT and the same Docker socket mount as the combined service.
For an existing queue, see [Split a combined state](#split-a-combined-state).
The runner needs no HTTP port. `--timeout-cap` sets its maximum container timeout
in seconds (default 3600); `--archive-cap` limits compressed input bytes. Attempt
files, logs and declared outputs stay on that host. The runner observes attempts
even while disconnected from the coordinator.

On the designated coordinator, mount every host's existing config file and write
a pool file. Host-file paths are relative to the pool file.

A host with a `limit` tests pool can enable `[admit_by_load]`. The coordinator
uses that runner's load for each pool separately, not host-wide CPU pressure or
the load on another runner. The same thresholds as in `wrq serve` apply: both the
10- and 60-second averages must be below `admit_below_load_pct` (default 70%)
for overbooking. The job's declaration must fit the pool's actual room under
`target_load_pct` (default 85%), unless the pool is empty and idle. The exception requires no running pool
members or uncertain inbound moves, both fresh load means zero, and the brake off.
For an ordinary tests-only wait without lending, the room breakdown can show target, busy CPUs,
ramp reservations and staged borrower reservations. Shared-pool waits with lending and CPU
reservations instead name the best eligible pool's measured room and any separate blocker.
Once measured, a ramp reserves only the declared CPUs it is not yet using; a staged borrower
past its ramp contributes only its measured use. Admission adds measured use from ordinary starts
and inbound borrowers until both pool windows cover their entry. Reclaim does not restart an attempt's ramp; the settling window
still starts at admission confirmation. Incomplete or stale per-container samples keep the fallback
reservation.
`[admit_by_load].start_confirm_secs` defaults to 120 seconds with the runner fence and coordinator proof handling; `0` disables it. Leave the key out of `host.toml` so the staged rollout uses the binary's default and the fallback build can still read the file. Runners without the fence keep the ordinary start and host-loss rules.
Priority orders jobs as usual until the oldest eligible general-side job has waited more than
`reserve_after_secs` (default 600; 0 disables the reservation), then that job reserves its declared
CPUs in every pool that can run it and takes precedence there, with age ties broken by priority
and then submission order. Age starts at submission (or resume), even before the first image check. The
reservation stays during that check but does not hold CPUs for a known build or retry. If one
pool fits the head now, a later job can start in the other pool without delaying it: the head's
route must still fit when the grant is confirmed, and memory and log reserve must cover both jobs.
If neither pool fits now, later starts in eligible pools must leave the head's room intact so it
can accumulate. A pool that cannot run the head is unaffected. For example, a target of 13.6 CPUs
and 5.8 busy leaves 7.8 for an 8-CPU head. A later 4-CPU gate that could otherwise start on that
pool waits: it would spend protected room and could overtake the head after the age threshold.
The queue reports `reserving: needs 8, best pool has 7.8 CPUs (tests pool)` instead of repeating
pool accounting; a fitting head deferred for its first image check says so. The room is a
snapshot, not an expected start. A grant or withdrawal clears the reservation; the next scan
picks from the jobs still waiting.
On pve, deploy with the default and leave `reserve_after_secs` out of `host.toml` until
both the new and fallback builds know the key. An older build rejects the explicit key;
with unchanged config it uses ordinary load placement and skip-ahead without CPU reservations.
The brake holds tests-pool admissions at `hold_pressure_pct` (default 90% over 10 seconds) and releases
at or below `resume_pressure_pct` (default 75%) if the 60-second average is
below hold. Missing or expired readings prevent shared-pool admission.
A load-enabled host can freeze a freeze-ready job in an overbooked
tests pool when its runner reports the sample window age and identifies the
attempt's runner instance. Container jobs opt in with `freeze = true`. A Forgejo
CI job opts in with a bare `freeze-ready` label in its workflow's `runs-on`, for
example `runs-on: [wrq-ci, cpu-4, mem-8, freeze-ready]`. The job and Hosts views
mark opted-in jobs. The legacy `freeze_ready` list in a forge table no longer
marks jobs. A label matching that forge's `job_label` is for routing, not freeze
readiness. If it is already `freeze-ready`,
replace that routing label in the host config and workflows before adding
`freeze-ready` back only to jobs that opt in.

wrq includes `freeze-ready` in its default runner labels. A registration with
its own labels must offer `freeze-ready:docker://<job_image>` alongside its usual
labels before a workflow requests it. For a marked CI job, wrq requests thaw once
it observes the cumulative per-attempt cap in `[forges.<name>].freeze_cap_secs`
(positive whole seconds, default 120), but the stall can last longer while
observation or thaw is pending; Forgejo's timeout keeps running.

A load hold survives a `host lost` outcome until the original runner instance
reports cleanup or proves the attempt is absent on recovery. A replacement
with the same host name cannot release the hold.

Enable `lend_tla_as_pool = true` at the top level of a host's `host.toml` to lend
its idle TLA CPUs. The switch defaults to off. The tests pool is always on and
uses `[cpus] general` with hard CPU quotas. Each eligible pool uses its own load and brake. A lent fit by
declaration takes precedence over overbooking tests; tests wins a tie. CPUs are never lent across
hosts. Forgejo CI can also borrow on its own host with `lend_ci_as_pool = true`.

When a TLA or Quint job needs lent IDs to start or thaw, the coordinator waits
for that host's runner to confirm that it moved the borrowers back to the tests
pool. The borrowers keep running. A model job on a different host neither
moves nor waits for those borrowers, even if the CPU numbers match.

Example pool file:

```toml
# Thousandths of capacity; 100 means ten percentage points.
volume_margin = 100

[[hosts]]
name = "pve"
context = "pve"
platform = "linux/amd64"
kinds = ["container", "tla", "quint"]
config = "pve.toml"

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
no values. The last four lists apply only to forge CI. For Forgejo, branches are
verified from the matching run's recorded push payload, not from the shortened
display ref (which can also name a tag). Other events without a verified branch
cannot match a branch rule. Repository matching uses the polling identity until
a successful forge API repository lookup. The project remains the intake project
(e.g. `repo-<id>` in instance scope); use `repositories` to match the resolved name.
Job names and actors must be known to match their lists; a default CI job name,
owner label, commit author or workflow label does not establish permission.
The policy adds to the host's existing
kind, platform, pin and privilege rules; it does not replace them.

Jobs can queue before forge metadata arrives. Jobs with no accepting host stay
queued; `wrq status` identifies the refusing rule per host. Restart the coordinator
to apply a pool-file change; it applies to placement, not to running attempts.
Queued Forgejo runs saved before branch verification are checked again against
the forge API. A direct job's temporary image-readiness pin is released if that
host's new accept list refuses it, so the job can wait for images on another host.
Model checkpoint and forge job pins do not move.

Stage the rollout: keep the pve configuration unchanged until the active
coordinator and every eligible fallback build understand `hosts.accept`. Only
then add a list to a pool host entry. Remove it before rolling back to any build
that predates support; no pve `host.toml` should gain an `accept` key.

Start `wrq coordinate --pool /etc/wrq/pool.toml` with a separate durable WRQ_ROOT.
All service modes take the same exclusive state-directory lock, so a runner and
coordinator cannot accidentally write the same attempts or cached snapshots.
Clients keep using their `context` (`wrq config set context NAME`) for that designated coordinator and its
`wrq-runner` container.

<!-- crates/wrq-coordinator/src/runner_transport.rs: Remote::call -->
The coordinator calls runners only via `docker --context HOST exec -i CONTAINER
wrq vm VERB`, not via HTTP. For remote hosts, configure SSH-backed Docker
contexts and make their SSH credentials available to the coordinator. Each
runner still uses its own local Docker. Its `--host` must match the pool entry's
name. An optional `container` entry defaults to `wrq-runner` and allows distinct
runner containers on one test daemon. A client reaching such a runner directly
sets `WRQ_RUNNER_CONTAINER` to the same name.

The coordinator commits each reservation before sending the content-addressed
archive. Legacy starts send it with `runner-start`; leased placements send it
with `runner-placement-prepare` (see [Placement leases and independent expiry](#placement-leases-and-independent-expiry)).
Both use the same Docker exec transport. Repeated requests return the saved
attempt. Coordinator restart observes committed admissions without starting
another attempt. Do not remove configured hosts from a saved pool; their
reservations and history still name them.

### Split a combined state

1. Hold the combined queue (`wrq queue hold --reason 'state split'`) and fence intake and controls.
   Settle in-flight starts, version work and Forgejo one-jobs before stopping the combined service;
   the restart drops their filtering sockets. Leave Docker and ordinary running containers in place.
   Capture the stopped writer's state with its SQLite sidecars. Never copy live databases.
2. Keep the original host name, CPU layout and host config in the new pool. On Linux (GNU `cp` and
   `sync`), run on the Manager-provided read-only snapshot:

   ```sh
   wrq split-state /mnt/combined-snapshot /srv/wrq-split --pool /etc/wrq/pool.toml --host pve
   ```

   The output must not exist. Require success and `READY`; if preparation fails, discard the
   incomplete output and retry from the unchanged snapshot. Compare job/history/sample counts and queued ids.
3. Keep the runner's original Docker daemon and state-volume binding: copying `runner/` elsewhere
   cannot redirect existing bind mounts. At cutover reuse the live attempt storage where Docker
   already holds those mounts; preserve the input snapshot separately. Mount `coordinator/` as the
   coordinator's `WRQ_ROOT`. Start the standalone runner before the pool coordinator, never alongside
   the combined service. Verify the original labelled attempts and reservations; then release the hold and restore intake.

If image fencing is configured, disable automated and manual image pruning and unset `WRQ_IMAGE_FENCE_DIR`
on the coordinator and runners until imported jobs finish. The split coordinator refuses to open if
fencing would strand imported jobs without reservations. Restore the setting before resuming pruning.

**Rollback:** Before either split service starts, discard the outputs and restart the combined service
on its original state. After split services write or settle work, recover the split layout; the old
snapshot does not contain those writes. Keep the snapshot intact.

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
existing log API, the coordinator holds disposable snapshots of runner logs;
the runner remains their owner.

<!-- crates/wrq-core/src/host_contact.rs: ContactPolicy, job_contact;
     crates/wrq-coordinator/src/pool_contact.rs: host_answered, contact_tick;
     crates/wrq-cli/tests/pool.rs: lost_contact -->
A host becomes silent after `[contact] silent_after` without a runner reply
(default `30s`) and stops receiving placements. It is marked down after another
`down_after` (default `2m`). Running jobs without a placement lease show
`lost contact` and keep their reservations during `lost_grace` (default `10m`),
measured from when the host became silent, not when it was marked down. If the
runner answers first, the coordinator resumes observing the existing attempt.
Otherwise the job ends `error: host lost` with a hint to resubmit.
A late reply does not revive it. Opting in to `rerun_on_loss` does not change
this legacy path: silence does not prove the old attempt stopped.
TLA CPUs an attempt may still occupy or acquire stay reserved on the lost host,
even after grace expiry or coordinator restart. They become reusable only when
the owning runner proves cleanup or confirms that the closed intake epoch never
started the attempt.

TLA execution uses the shared expansion and supervisor, and
resubmissions return to the recorded host with a new attempt identity. Configure
the same pinned checker image and advertised engine identities on TLA-capable
hosts; submission policy comes from the first such host in name order.

`wrq tla resume ID` checks the checkpoint through the recorded host's runner and
queues the fresh attempt first on that host. A checkpoint on the coordinator or
another runner cannot satisfy that check. Running jobs retain their reservations;
resume still obeys the host's CPU, memory and lending rules. Kept checkpoints
and their input archives survive log expiration, maintenance before observation
and restart.

The coordinator periodically sends each runner the checkpoint references still
owned by jobs on that host, including active attempt identities awaiting
observation. A runner keeps a newly accepted identity until the coordinator explicitly
retires that identity after final observation. Older snapshots cannot retire a start
they predate. Retirement permits pruning even if historical facts name a checkpoint.
Finished attempts without a checkpoint follow ordinary retention independently.
A resumed job that succeeds or a paused job that is
cancelled retires the old reference, so later maintenance can prune its checkpoint
and input archive. Paused jobs continue to receive runner-side log expiration;
their final paused outcome and checkpoint remain available through the coordinator.

## Placement leases and independent expiry

The example [`wrq-watchdog.container`](../examples/job-host/wrq-watchdog.container)
runs `wrq placement-expiry` as a separate Podman Quadlet container service. It must not stop or
restart with `wrq runner`: runner restarts deliberately leave sibling job
containers running.

- Install the Quadlet unit under `~/.config/containers/systemd/wrq-watchdog.container`,
  mounting the same local Podman socket and `wrq-state` volume (or private `placement-expiry`
  directory) that `wrq-runner` uses. Use one directory/volume per runner; it must not be writable
  by jobs.
- From the engine-owning user account, use `systemctl --user daemon-reload`
  and `systemctl --user enable --now wrq-watchdog.service`.
  Ensure the user service manager stays up when the operator logs out. Check
  the unit journal for expiry faults. Stage without adding any entries by hand.

A runner can advertise settlement support only while the continuous enforcer holds
its `settlement-ready` lock in this directory and both processes see the same absolute
engine storage root (`DockerRootDir`, Podman's graph root). Use distinct storage
roots for separate engines on the host; do not pair endpoints in namespaces that
report the same path for different stores. If the enforcer cannot publish readiness at startup, it still scans
for expiry; check the journal and restart it after fixing the fault. A dead
enforcer's readiness file is not enough. Both processes must see the same
local filesystem and its advisory locks. Use an engine endpoint that stays
bound to that engine while placements are live. Upgrade the independent enforcer
before using settlement, and run only one enforcer per directory. Drain leased
attempts and their preparations before rolling back either service.

Leased placement is automatic for the first attempt of an ordinary container job on
a runner that advertises preparation, launch authorization, and settlement support.
A successor created by fenced take-back also needs a runner advertising successor support;
other non-initial attempts are not covered. Jobs with declared outputs, configured scratch,
prepared images or an image reservation, freeze-ready jobs, the declared-image tools path,
Forgejo one-jobs, TLA and Quint checks, and runner version builds keep the legacy path.
Local execution without a pool does not use placement leases. The 600-second output copy limit and
scratch directory deletion do not fit the bounded settlement path. Freeze-ready jobs
retain their active-time timeout. The placement preflight only admits ordinary
service images with the default, `missing`, `if_not_present` or `never` pull policy.
Image-backed mounts, models, providers, refresh policies, explicit platforms,
builds and external Compose definitions use legacy start, as do settings not
recognized by the preflight. Projects declaring external volumes or networks,
or any configs or secrets, also use legacy start: these inputs are not
preflighted before create.
Compose applies the original settings unchanged. Preparation refuses resolved
builds, image-backed mounts, models and providers before create.
If readiness disappears after discovery, the attempt does not fall back to `runner-start`.

The runner resolves Compose and pulls missing images before recording that a create may
be in flight. A failed pull can therefore clean up on the same boot. Once create is
in flight, losing its result still requires proof it is settled. The runner creates
containers without pulling or starting them and saves the preparation. The coordinator saves the execution grant before sending
launch authorization to that runner; neither the lease clock nor the attempt's run time
includes preparation. After a lost reply or restart the coordinator can observe the saved
preparation, or resend the same journaled authorization without starting the containers twice.
The separate preparation window is 20 minutes from placement. The runner removes an
abandoned preparation without starting it; the coordinator keeps any host-loss hold until
cleanup is confirmed by the selected runner.

The coordinator saves each renewal deadline before transport. It renews a live grant every 15 seconds by default, extending its deadline up to
60 seconds from issue. New renewals stop at the attempt timeout; the last renewal
can extend up to 30 seconds past it for a normal stop. Before local expiry the runner
can verify that every owned container is absent or stopped with restart disabled on
the same engine. It then durably seals the execution lease and records a separate
75-second settlement grant: up to 30 seconds for log capture, 30 seconds for cleanup
engine calls and 15 seconds for report delivery including clock error. This grant
never authorizes execution. The enforcer leaves the stopped containers in place
until the grant expires or verification fails. Once no containers remain, it records
verified absence without shortening the report window. Normal runner cleanup can remove them
after saving the logs and terminal snapshot. The coordinator accepts a cleaned
terminal report from the placed attempt only inside its settlement grant, with five
seconds allowed for clock error. Keep both clocks nondecreasing and within five seconds
of each other across restarts.

When the last issued deadline plus the 90-second grace passes, or a preparation
is lost or expires without a grant, the coordinator takes back the placement. By default the
job ends `error: host lost`. A job that sets `rerun_on_loss = true` in its job
file can instead return to its original queue position and priority, with the same
job id and a new attempt identity. It may repeat work whose outcome was not reported
in time; opt in only if that is acceptable. The third fenced loss ends the job by
default (`error: host lost; … lost 3 times`). A returning runner cannot report or
finish the old attempt on behalf of its successor. The old host's reservation
stays held and that host takes no new placements until its runner proves cleanup.

A successor waits if no eligible upgraded runner is available; it never falls back
to legacy start. Upgrade runners first, then the coordinator. Older or unready
runners keep the legacy `lost_grace` path for initial attempts. Expiry does not
shorten log retention for a clean settlement the coordinator already accepted.

The optional `[placement_lease]` table in `pool.toml` sets `lease_secs` (60),
`renew_secs` (15), `grace_secs` (90), and `max_losses` (3, including the initial
attempt; `1` disables reruns). The lease must be longer than the
30-second transport idle timeout and shorter than every host's `lost_grace`.
Renewal must be positive and leave at least 30 seconds before expiry for the
normal stop window. Take-back grace
must be at least 90 seconds and at least 30 seconds longer than the lease, leaving
20 seconds beyond the lease, five-second clock error and five-second stop bound.
Without the table, hosts whose `lost_grace` is 60 seconds or less use the legacy
path. No `host.toml` change is needed. Do not submit lease requests manually.

Before rolling back the coordinator, hold admission, let preparations and leased
attempts settle, withdraw any queued fenced successors, and verify that their old
CPU and load holds have cleared. A build that predates lease support cannot
interpret the journal even if the optional table was never present. Remove any
unsupported options from the pool file before loading it with an older build.

Without a verified settlement grant, the enforcer's stop proof remains a fresh
successful local engine listing, after
force-removal, finding no containers whose inspected labels match the runner,
host and attempt. A command exit, timeout, or failed listing is not proof.
The enforcer records the verification time, so a late stop is not a timely
one. The five-second deadline assumes a functioning local engine, durable
state, and a scheduled enforcer; verify the bound on each target before enabling
lease placement. If verification fails, the lease stays sealed and is retried.

## Mgr identity and trusted peers

Leave `[mgr]` and `[[peers]]` out of deployed pve files and `examples/mgr-host`
until the baked fallback build accepts both keys. Old pool files without them
need no change. This configuration does not open any peer connection or send jobs.

The optional top-level `[mgr]` table names a `key_file`. A relative path
is relative to the pool file; choose an existing, owner-controlled directory on
a durable writable mount outside job worktrees. On first start, the coordinator
creates a mode-0600 file; later starts reuse it. Keep it private and back it up securely:
losing it changes the public identity. Run `wrq mgr id --pool /etc/wrq/pool.toml`
where the file is readable to print only the existing public key.

Each top-level `[[peers]]` entry describes one trusted peer: its display `name`,
public `id`, explicit `accept` table (the same rules as a pool host), positive
`max_cpus`, `max_memory` (e.g. `8GiB`), and supported `kinds`. Duplicate public
keys are refused. With no entries, the allowlist is empty.

## Forgejo CI

The coordinator reads the first host config in host-name order with a
`kind = "forgejo"` table and polls each of its Forgejo tables by name, even when
that host is unavailable. By default a forge still pins its jobs to that host:
mount `token_file` and `registration_file` on the coordinator and mount
`registration_file` at the same path on the runner.

To let a forge's jobs run on any eligible host of the settings host's platform,
set `registration_secret = "forgejo-card"` in its existing `[forges.<name>]` table
in the coordinator's copy of the config. The coordinator still needs `token_file`
for polling and outcome lookup. It does not need the runner registration for
this forge. Install the registration for that forge separately in **each** eligible
runner's secret store (a mode-0600 `/run/secrets/forgejo-card` inside the runner;
`WRQ_RUNNER_SECRETS_DIR` can set a different local directory). The name accepts
only ASCII letters, digits, `-` and `_`. The start request sends only the name,
not the registration or the coordinator path. A missing or unreadable registration
refuses the start with an error naming the secret. A configured `ca_file` or
non-default `docker_socket` still pins the job to the settings host, even with
a named registration. With the default `/var/run/docker.sock`, ensure the socket,
image and network are available on every eligible runner.

`wrq forgejo check` checks only the legacy `registration_file`; a pass does not
verify a named registration. For a named setup, enter each eligible runner
container as the runner user and check the mounted file without printing its
contents. For example, with the default secret directory:

```sh
card=/run/secrets/forgejo-card
test -f "$card" && test -r "$card" && test "$(stat -Lc '%a' -- "$card")" = 600
```

Use the runner's configured secret directory if it differs. Then run a small
workflow for that forge and confirm it starts and reports a result; the mount
check alone does not verify Forgejo accepts the registration. Keep the poll
token on the coordinator and the card on each runner during these checks.

Stage the coordinator, eligible runners and their baked fallbacks before setting
`registration_secret`. No runner `host.toml` change is needed. An older coordinator
refuses the new table key, and an older runner receiving an opted-in start refuses
it because the legacy registration path is empty. To roll back, hold admission,
settle the opted-in jobs, and restore the legacy config and registration mounts
before restoring the old builds.

Job detail shows the forge name when known. When the settings host has several forges,
Hosts and job lists label the CI jobs and Stats groups finished CI jobs by forge.
An `accept.repositories` refusal identifies the named forge and the repository;
the policy still matches the repository string alone.

The Manager makes the hard cut from `[forgejo]` to `[forges.<name>]` during
a stopped-service upgrade. Rebuild the baked fallback first. Hold admission,
verify that no `ci-` job is active, and save the ledger and old `host.toml`
together in the [single deploy backup](pve-operator.md#deploy-backup-retention).
Replace the config and builds together while stopped; do not mix builds and
configs from opposite sides of the cut. Roll back the old file and old builds
together. Follow the
[pve cutover runbook](pve-operator.md#named-forge-config-cutover) and the pool
restart order below.

## GitHub CI configuration

Each GitHub table (`[forges.<name>]` with `kind = "github"`) is named locally on its host. The coordinator polls configured repositories and launches ephemeral JIT runners through the ledger. The Hosts page reports the forge status without exposing credential paths.

To inspect a local copy of the host config, run `wrq github check --config <local-host.toml>`.
If more than one GitHub table is present, select it with `--forge <name>`. This read-only check
supports `repositories` and `organization` discovery with a mode-0600 `token_file` and an API
endpoint trusted by the client's system TLS store. It does not use the table's `ca_file` or
support App credentials. It does not configure or start anything on a pool host.

```toml
[forges.cloud]
kind = "github"
repositories = ["example-org/example-repo"]
token_file = "/path/to/github-token"
job_label = "wrq-ci"
image = "example.invalid/actions-runner:current"
```

Do not install this table before the coordinator and runner builds that read the config, including
their baked fallbacks, accept it. Do not add it to pve's config or examples before that cut.
A GitHub table is not considered when choosing the Forgejo settings host or
listing its Forgejo tables. A GitHub-only host cannot mask a later settings host.

The named GitHub runner image is protected if present and is not required for startup or
version-image recording. To roll back to a build that already supports named Forgejo tables,
stop the services that read the config, restore their saved files without the GitHub tables
and select the matching builds before restarting. The committed ledger remains readable by
that predecessor; its Forgejo map does not contain GitHub entries. See the
[operator guide's named forge cutover](pve-operator.md#named-forge-config-cutover) for the full
GitHub key list and the rollback to a build that still requires `[forgejo]`.

## Upgrades and config changes

The pool uses **service restarts**, not live switching. Do not use `wrq reload`,
SIGHUP, or `just runner-deploy` for a pool service. Use the following order for an
upgrade involving both services, or skip the service that has not changed.
A guarded runner restart requires a coordinator reachable by Docker exec from
that runner's host. For the first guarded rollout, use a coordinator build that
supports `pool-runner-address`. If the coordinator runs directly on its host,
move it into a container in step 2 before restarting any runner.

**Fenced successor rollout exception:** Follow steps 1 → 3 → 2, then verify and
release the hold as below. Upgrade every pool runner before upgrading the
coordinator to enable fenced successors. If the existing coordinator is not
yet reachable through Docker exec, move it into a container on a compatible
pre-successor build as a separate prerequisite before this rollout.

1. **Prepare and hold admission.** Stage the builds and configs on their own hosts.
   Make sure the new coordinator can talk to both the old and new runners, and
   check that fallback builds can read the resulting durable state and configs.
   If mixed versions are not supported, drain the pool first and keep admission
   held until every host is on compatible builds. For checker-pin changes also
   follow the [pin cutover procedure](job-host-operator.md#deploy-to-one-host-at-a-time).
   Point the client at the pool coordinator. Run
   `wrq queue hold --reason 'pool upgrade'` and `wrq queue status`; confirm a
   manual hold, not a time-limited deploy hold. This stops admission across the
   pool, not submissions or running jobs. Record the hold and do not release it
   or change the pool topology during the rollout.
2. **Restart the coordinator.** Do this before step 3 except for the fenced
   successor rollout above. Stop `wrq coordinate`, install the new
   executable or image and start it against the existing coordinator
   `WRQ_ROOT` and intended pool file. For a move from a native process, stop
   the old service and disable its automatic restart. Use the coordinator
   image's `wrq` entrypoint with `coordinate --pool /path/to/pool.toml`. Bind the existing
   coordinator state directory read-write at its original absolute path and
   set `WRQ_ROOT` to that path; do not create a new ledger. Mount the pool file,
   host configs, and Forgejo credentials at their existing paths, and make
   the coordinator's Docker contexts and SSH credentials available inside the
   container. If a context uses a local engine socket, mount that socket too.
   Preserve the HTTP bind and published endpoint. On each runner host, configure
   a Docker context that reaches the coordinator's container; check it with
   `docker --context COORDINATOR_CONTEXT exec COORDINATOR_CONTAINER wrq version`.
   Keep the native process stopped, and confirm the original hold and queue
   before proceeding. This restart also picks up edits to the host
   files the coordinator reads. Do not replace any runner or stop Docker
   in this step. The durable queue, hold, reservations and history survive;
   running jobs keep executing and their runners keep observing them. Clients
   may temporarily lose control requests, status and live logs. The replacement
   observes the committed attempts instead of sending their starts again.
   Verify `wrq version --runner --long`, the original hold, and the Hosts view
   before proceeding. If something fails, stop the rollout with admission held;
   restart the previous build only if it can read the current state and config.
3. **Restart runners one host at a time.** Leave the Forgejo host until its
   active one-jobs finish. On each Podman host, as the account owning its
   Quadlet, stage the new `Image=` or executable and
   any local host config, then run `systemctl --user daemon-reload` if the unit
   changed. Keep the same host name, mounts, runner `WRQ_ROOT` and Docker
   engine. For a coordinator reachable through Docker exec as above, use:

   ```sh
   WRQ_RUNNER_CONTAINER=wrq-runner just runner-restart coordinator-context coordinator-container
   ```

   The two arguments name the coordinator's Docker context (on this machine)
   and container. The environment variable names the **local runner**; set
   `WRQ_CI_SOCKET` if its local Podman socket is non-default. The guard checks
   that the named coordinator's pool actually addresses this Quadlet container,
   takes or reuses the coordinator's manual hold, and refuses if Forgejo
   one-jobs on this host are starting, running or stopping. It checks for live
   local one-job containers even if the coordinator no longer lists them.
   On refusal, leave the hold in place, let the jobs finish and retry. Do not
   bypass the guard: restarting the runner closes its filtering socket and
   interrupts active Forgejo Docker streams. Restarting only the coordinator
   does not close that socket.

   Ordinary job containers, attempt files, logs and checkpoints stay on the
   host. The new runner adopts surviving containers by label, not by launching
   another job. Status, log relay and runner-side controls may lag while the
   runner is away. A silent or down host does not receive placements and
   rejoins automatically when it answers. Finish within the contact grace for
   unleased jobs. For leased jobs, keep the independent enforcer running and
   restore renewal before the currently held deadline, not the coordinator's
   later take-back deadline. If you cannot guarantee that window, let leased
   jobs finish before restarting. A job ended as `host lost` is not revived.

   Before moving to the next host, confirm the guard reports readiness: the
   replacement must answer with its original runner identity through the
   coordinator's configured address and protocol. Check the intended build with
   `docker --context HOST exec RUNNER_CONTAINER wrq version --long`, and verify
   the loaded config and that this host is up in the coordinator's Hosts view.
4. **Release admission.** The guard never releases the hold, even on failure.
   Once every affected service is verified and all required hosts are up, use
   `wrq queue release` against the same coordinator. Confirm new jobs can be placed.

Stage the lending rollout: before adding `lend_tla_as_pool` to a `host.toml`,
make sure both the coordinator and that host's runner support pool lending and
that any fallback binary which may read the file already understands the key.
A fallback to a coordinator that still refuses lending in a pool requires a
compatible config and ledger; do not roll back past ledger schema 6 while holds
may remain.
