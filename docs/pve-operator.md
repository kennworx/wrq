# pve operator notes

These notes describe the rootless Podman deployment used on pve for
. For a new machine that only runs
wrq jobs, see [Bring up a job host](job-host-operator.md).

## Attribute process writes

On the pve host, run `node just/scripts/io-writers.ts` as a user able to read
host `/proc/<pid>/io`, `stat`, `comm` and `cgroup`, and inspect rootless Podman
containers. It takes two samples 20 seconds apart and groups decimal MB/s by job
and command, with each PID shown separately in descending rate order. Container IDs
without a `wrq.job` label and `(host)` stay visible. Permission warnings mean the
result is incomplete. Rates are **non-additive and inclusive**: Linux includes
waited-for children's writes in a parent's counter, so summing rows can double count.
A child that starts or exits between samples can contribute to its parent's rate.
Rates alone cannot attribute writes to the parent or choose a path. The Manager uses
open-file evidence (`/proc/<pid>/fd` or `lsof`) and host mount mappings to identify
paths and drives; counters include writes to all devices, not just the system drive.

## Reclaim local Cargo build space

When the machine running Bosun Worktrees is low on disk,
an operator can remove the local `target/` of a **closed** Worker without removing its Worktree.
This is not the runner's disposable `/work/target` volume. Clean one Worktree at a time and
keep it closed and unavailable for new activity until the checks and cleanup are complete.

1. Log in directly to the Linux host (host console or SSH to the host OS), **not** to the
   Orca container or another PID namespace. The scan needs the host PID namespace and
   the host's `/proc`, with access to all processes as root. Check the `/proc` mount below;
   reject container procfs or restrictions such as `hidepid=2` or `subset=pid`. An empty
   `lsof` result inside a container does not establish that the Worktree is unused.

   Verify the Worktree's absolute **host** path: inspect the container's mounts on that host
   and map the container mount destination to its host source, preserving the Worktree's
   relative path within the mount. If full process visibility or the path mapping cannot be
   established, skip cleanup. Set `worktree` to the verified path with no trailing slash.
   From a shell **outside** the Worktree, run these read-only checks:

   ```sh
   findmnt --mountpoint /proc --output TARGET,FSTYPE,OPTIONS
   git -C "$worktree" rev-parse --show-toplevel
   git -C "$worktree" ls-files -- target
   findmnt --list --output TARGET
   sudo lsof +D "$worktree"
   ```

   The Git root must match `worktree` exactly, and `ls-files` must succeed and print nothing.
   The mount list must show no mounts inside the Worktree, including bind mounts. A nested
   mount can hide processes from `lsof +D` and make recursive removal unsafe. The `lsof`
   scan must show no users of the Worktree (including open files and working directories;
   an empty result exits 1). Skip this Worktree if any process is listed, a check fails or
   warns, or you cannot rule out use via another mount path or namespace.
2. Confirm `target/` is the generated Cargo directory, not a symlink or a place where
   you kept anything you need. Record its size and the available space:

   ```sh
   test -d "$worktree/target" && test ! -L "$worktree/target" &&
     du -sh -- "$worktree/target" && df -h -- "$worktree"
   ```

   Only after all checks pass, remove that directory and verify it is gone:

   ```sh
   rm -r --one-file-system -- "$worktree/target" &&
     test ! -e "$worktree/target" && test ! -L "$worktree/target" &&
     df -h -- "$worktree"
   ```

   Compare the available space with the earlier `df` reading. The next local Cargo build
   regenerates `target/` and starts cold there. Leave sources, any external `CARGO_TARGET_DIR`,
   and the shared CI caches alone.

## Host config

`WRQ_HTTP_LOG_CACHE_MAX_AGE_SECS` sets the pool coordinator's HTTP log snapshot cache maximum age since last access (default 604800 seconds; zero or invalid values use the default). Set it in a persistent [Quadlet drop-in](#how-the-runner-comes-back-after-a-host-restart), not by exporting it before `just runner-up`.

Copy [examples/mgr-host/host.toml](../examples/mgr-host/host.toml) to a local file and set
`WRQ_RUNNER_CONFIG` to its path when starting the runner. The checked-in example is pre-cut:
for a build with, apply the [named forge header change](#named-forge-config-cutover) to the copy
before passing it to `just runner-up`. Do not use the recipe's default example with that build.
The example records the layout the owner
decided for pve (, changed by
): CPU ids 0–3 are the owner's and are never
listed (no wrq job and no Worker's CI uses them), `general` (tests and container jobs) is
ids 16–31 (16 ids, which tests share as the tests pool, below) and `tla` (TLA and Quint) is ids 4–15, which container jobs may borrow under the cap below.
The example memory is 125 GiB total with a 5 GiB reserve, leaving 120 GiB usable. Verify the
guest's visible CPU ids and memory before using it; these values are declarations, not hardware
discovery.

`[cpus] policy` accepts `any` (the default), `prefer-performance`, `prefer-efficiency`,
`require-performance` or `require-efficiency`. `[cpus.jobs]` overrides the policy by job-file
name, for example `gate = "prefer-performance"`.
A container job takes a tests-pool share or, when enabled and the pool cannot admit it, an exclusive
loan entirely from idle TLA CPUs. It never combines the two. With known topology, an exclusive
loan takes only whole performance cores, counts every borrowed thread against the cap and cannot
satisfy `require-efficiency`. The loan does not use `[cpus] mix`. Without trustworthy topology,
the loan uses idle logical TLA CPUs. A full tests pool remains the waiting reason when a loan
cannot admit the job.
When a request is rounded up to whole cores, `wrq status`, `wrq ls` and the Jobs page say, for
example, `asked 3 CPUs, got 4: whole cores`. Running jobs keep their IDs on reload.
The topology is read when the service starts, so a reload changes the policy settings but does not read it again.

The `[images] keep_versions` host setting defaults to 2 and must be at least 1. It selects how many runner versions' images automatic image retention keeps. A switch queues a retention pass, persisted across restarts; passes run at most daily and skipped passes stay queued. Image records written before the format with an authoritative expected-name list are unusable for retention: if a kept version has one, pruning skips the whole pass. The first version to record that list at its own start is the first that can be used.

The combined service and standalone runner record configured images after becoming ready and report `batch n of m` in `startup.log` (also in `wrq version --runner` on the combined service). Startup recording, scheduled sweeps and version retention, and job image cleanup use batches of at most `image_inspect_batch` IDs (default `100`), with a 30-second deadline per inspection and one retry. Standalone administrative inventories such as declared base image pruning and unlabelled image adoption use the fixed default of `100`.

The **host image report** in `wrq status`, `wrq version --runner`, and the Hosts page shows distinct images (including untagged ones), how many are wrq-labelled, their estimated summed size (shared layers can count more than once), and when the last reported sweep started and how many images it removed. Set top-level `image_count_warn` (default `300`) and restart or switch the runner; a count strictly above it warns without blocking jobs. The report lists counts by keep reason and the remaining images without repository tags separately. The runner warns after three consecutive completed sweeps above the limit without a confirmed removal. These are sweep-time figures, not a live disk measurement; no report is available before the first inventory, and a failed inventory leaves the previous report in place.

The **image sweep** runs after readiness on deploy and every `image_sweep_interval` (default `10m`). It tries non-forced removal by ID of unused managed dangling images whose exact ID is recorded by a local ended attempt, and runner-scoped prepared Compose images older than `image_prepared_min_age` (default `3h`). A build's job label only locates the attempt record; an inherited label cannot prove that wrq built the image. The scheduled sweep needs the runner's own content-keyed build tag before it can remove a tagged job image; inherited labels do not establish tag ownership. It defers shared tagged images when queued build keys are unresolved or unavailable. One-time job image cleanup still uses `image_job_min_age` for ordinary tagged job images (default `1h`). On the combined service, a plain `wrq reload` applies these top-level positive durations at the next sweep check: the new interval is measured from the last pass's start, and a pass already running keeps its age floors. A runner without a coordinator reads them at startup. See the [fallback config warning](#fallback-compatible-host-config). The sweep leaves unlabelled images alone. It protects the IDs behind exact configured and current references, queued build keys, active claims and container use; a component label or a tag pattern is not a pin. For runner images owned by this host and runner container, it keeps the running version and the previous two, plus newer versions, launcher and rollback protection, and builds still present in the state volume. Volume directories follow the existing daily retention rule. The launcher logs its selection and passes `WRQ_LAUNCHER_VERSION` to the service; if an old launcher omits it, retention logs the skip. Regenerate the unit and restart it with an updated launcher image to enable this on an older installation. Obsolete single-tag images are re-inspected and removed by ID without force. The scheduled sweep holds the alias guard only while creating a per-image removal reservation, never while reading the engine inventory or waiting for deletion. wrq alias lookups and publications reject an ID under that reservation. The sweep logs the count and total inspected size of obsolete multi-tag runner images and keeps them because the engine cannot untag conditionally by ID.

Each scheduled pass makes up to 128 removal attempts and stops starting them after ten seconds in the removal phase. Inventory and an in-flight engine call keep their own deadlines. The next pass starts after the last attempted ID and wraps at the end, so a permanently refused prefix does not starve later IDs. The cursor resets when the runner restarts. The sweep rechecks the time limit after persisting each reservation so a slow write cannot start a new removal attempt after the window. Unused managed dangling IDs that lack trusted proof are kept and reported as `unverified provenance`. The [one-time cleanup preview and operator-acknowledged apply](#preview-and-clean-up-job-images) still protects images whose `wrq.component` is `ci-image`, even when they inherited that label and have no tag. It does not clear that legacy backlog; safe cleanup remains outstanding in. Prepared-build provenance is tracked in.

Immediately before each removal, the sweep re-inspects the reserved ID and skips changes to its tags or digests. A direct engine writer (for example a deploy script or another runner on the same engine) can still attach the only tag to that same dangling ID between the final inspect and the non-forced `image rm`. The engine can then remove the newly tagged image; it does not support deletion conditional on the tags seen by the inspect.

### One-time cleanup of old dual-tag runner images

The operator runs this once during a standard-unit deploy restart, outside. In Bash from
the wrq checkout, use Docker exec only, not the client's configured HTTP URL.

```bash
set -euo pipefail
context=pve host=pve owner=wrq-runner
docker=(docker --context "$context"); d=("${docker[@]}")
source just/scripts/runner-deploy.sh
bind_runner {
  local version
  cid=$("${d[@]}" container inspect "$owner" | jq -er --arg h "$host" --arg n "$owner" '
.[0] | select(.State.Running and.Config.Labels["wrq.managed"] == "true"
      and.Config.Labels["wrq.component"] == "runner" and.Config.Labels["wrq.host"] == $h
      and.Config.Labels["wrq.runner"] == $n) |.Id | select(test("^[a-f0-9]{64}$"))') || return
  [[ $("${d[@]}" exec "$cid" docker --host unix:///var/run/docker.sock \
    container inspect --format '{{.Id}}' "$cid") == "$cid" ]] || return 1
  name=$cid
  version=$("${d[@]}" exec "$cid" wrq version) || return
  [[ $version =~ \(protocol\ ([0-9]+)(,\ build\.+)?\)$ ]] || return 1
  client_protocol=${BASH_REMATCH[1]}
}
request { deploy_request "$1" | jq -ec 'select(.code == 0 and.error == null and.recovering == null)'; }
bind_runner || exit 1
request queue-hold | jq -e '.queue_hold != null'
drained { request queue-status | jq -e '.queue_hold != null and (.drain.jobs == [])'; }
```

Run `drained` before restarting and again after `bind_runner` on the new service. Keep the hold and
inspect `request ls` (all Jobs). Exclude other engine writers and version or queue changes; a hold
alone does not establish quiescence. Stop on any failed check. Then preview:

```bash
running=$(request version | jq -er '.runner_version | strings |
  select(test("^[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9]+)?(-g[0-9a-fA-F]{40})?$"))')
ids=$("${d[@]}" image ls --all --quiet --no-trunc --filter label=wrq.component=runner-image)
[[ -n $ids ]] || exit 0
readarray -t ids < <(printf '%s\n' "$ids" | sort -u)
"${d[@]}" image inspect "${ids[@]}" | jq --arg run "$running" --arg host "$host" --arg owner "$owner" '
  def order: split("-g")[0] | gsub("-"; ".") | split(".") | map(tonumber);
  ($run | order) as $running |
  [.[] |.Config.Labels as $labels | $labels["wrq.version"] as $v |
   select($labels["wrq.managed"] == "true" and $labels["wrq.component"] == "runner-image"
      and $labels["wrq.host"] == $host and $labels["wrq.runner"] == $owner)
   | select($v | strings | test("^[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9]+)?(-g[0-9a-fA-F]{40})?$"))
   | select(any(.RepoTags[]?; ltrimstr("localhost/") == ("wrq-runner:" + $v)))
   | {id:.Id, version: $v, order: ($v | order), tags:.RepoTags, bytes:.Size}
   | select(.order < $running)] as $older |
  ($older | map(.order) | unique | reverse |.[1]) as $cutoff |
  $older[] | select($cutoff != null and.order < $cutoff and (.tags | length) == 2)'
```

These are only candidates. Keep the initial launcher selection (`"${d[@]}" logs "$cid"`), versions in
`"${d[@]}" exec "$cid" ls -la /var/lib/wrq/versions` and rollback versions. Read the config with
`"${d[@]}" exec "$cid" cat /etc/wrq/host.toml`. Stop unless all checks are conclusive. For each candidate:

1. Check **all** containers, including stopped ones: run `"${d[@]}" ps --all --no-trunc --quiet`
   and inspect the returned containers with `"${d[@]}" container inspect --format '{{.Image}}' <ids>`.
   Compare the full IDs, ignoring an optional `sha256:` prefix. Skip a candidate used by any container.
2. Check the host config and active and queued Jobs' resolved Compose image references, including
   sidecars, declared base images and Forgejo images. Resolve each reference with
   `"${d[@]}" image inspect --format '{{.Id}}' <reference>`. Skip any matching ID or tag, and skip
   if you cannot verify all sources of references or if any check fails.
3. Without rebinding, rerun `drained` and `request version | jq -e --arg v "$running" '.runner_version == $v'`.
   Stop on failure.
   Re-inspect the full candidate ID and both previewed tags immediately before removal. Check that
   ownership labels and the exact tag set still match the preview and both tags still resolve to
   that ID. **Skip a candidate if a tag moved or any evidence changed.** Try
   `"${d[@]}" image rm --no-prune "$id"` with the full `sha256:…` ID; never use `--force`.
   If the engine explicitly refuses because two tags remain, only while engine writes are still
   excluded and after repeating the checks, untag the verified extra `wrq-runner:deploy-*` tag
   with `"${d[@]}" image rm --no-prune "$deploy_tag"`. Do not untag unknown aliases. Recheck
   that the sole remaining version tag still resolves to the previewed ID, then retry the
   non-forced removal by ID. On any other refusal or uncertainty, leave the image alone.

When done, release the hold with `request queue-release` on the same pinned container if you set it for this procedure.

### Preview and clean up job images

On the single-host runner, `wrq images clean-job-images` previews the count, estimated size (including shared layers), newest and oldest candidates, and counts kept by reason. Preview and apply use the age floors from the latest successful host config reload. `--min-age 2h` overrides the age for ordinary job images and requires managed dangling images to have a `wrq.created` timestamp older than that age; the runner-scoped prepared image floor is unchanged. Without both `--yes` and `--engine-quiescent`, this is always a read-only preview, including while the queue is held.

After previewing, hold the queue for the switch and drain running Jobs and in-flight starts and builds. Then run `wrq images clean-job-images --yes --engine-quiescent`. Follow the one-runner-per-engine rule: shared-engine apply is unsupported. By passing `--engine-quiescent` you acknowledge that no other runner has live claims or unresolved reservations on this engine and that no other runner or direct engine writer (a deploy script, manual `podman tag`, or build) will act until apply ends. The participating runner fences its alias publication and image claims throughout the request. It re-inspects each batch immediately before non-forced deletion by immutable ID and skips changed tags. An immutable ID does not stop a direct writer from attaching a tag after re-inspection; the locks cannot protect against that race. The command streams progress and reports acknowledged removals, estimated bytes and changed-tag skips. A failed batch remains reserved until its delete is known to be settled; see the sweep reservation clearance procedure below. Runner stop drains the dispatched batch without starting another. If the CLI loses observation, the outcome is unknown: do not rerun apply or release the queue until the apply and any pending deletes are confirmed settled. Release the queue when the operation and switch have settled.

Teardown queues the job's claimed prepared image IDs after container cleanup, then attempts guarded removal off the service loop after `image_teardown_grace` (default `2m`). A prepared image can be selected during readiness just as the sweep or another job's teardown removes it. Immediately before Compose create, the runner inspects and claims the image ID even for a tokenless start. If removal won, the runner records a visible pre-create failure instead of starting with a missing or reserved image. Resubmit the job to rebuild a removed image. If create's outcome is uncertain, the claim remains protected. A delete without a successful reply leaves `attempts/image-sweep-pending-<image SHA without sha256:>` in the runner state; with the runner stopped, confirm engine quiescence before clearing the marker or rolling back to a binary that does not honor it.

The optional `[storage] scratch_dir` is an absolute host path with no default. For pve, set
`scratch_dir = "/srv/ci/scratch"` under `[storage]` in `host.toml`. The operator must create the
directory before starting the runner and make it writable by the runner's user; pve's existing
directory is writable by the rootless Podman user. `just runner-up` puts the path in the runner's
Quadlet at the same path inside and outside the container. After enabling it, run `just runner-up`
and restart the runner unit once using the printed commands; `just runner-deploy` only switches the
executable and cannot change mounts. Disposable directories use
`<scratch_dir>/<instance-id>/<project>/<run>/<volume>`, isolated by the durable runner instance id.
TLA and Quint jobs using tlx or TLC put `/job/state/scratch` on this pool. Their retained
checkpoints and recovery copies stay on the system disk.
Without `scratch_dir`, every model check keeps engine scratch in the container layer.
wrq's CI jobs use disposable volumes for `/work/target` and `/work/tmp`: scratch-backed when configured, otherwise daemon-backed; neither is the Worker's host `tmp/`.

Preview declared base image retention with `wrq images prune --base-images`. In a pool,
use `--host <name>` when there is more than one host. The selected host's
`[images] keep_base_versions` (default `3`) keeps the newest versions per base image name.
The preview also keeps alias targets and images used by existing containers, and only considers
versions labelled `wrq.managed=true` and `wrq.component=job-base-image`. Live Compose or
Forgejo jobs can make the preview report no candidates: a declared base covers only the main
service, and wrq cannot establish every image reference.

To configure the fence, first stop intake and finish all Compose and Forgejo jobs.
Provision one persistent local directory and bind-mount the same directory into every wrq
service using that engine; set `WRQ_IMAGE_FENCE_DIR` to its absolute in-container path. Keep it
separate from job mounts and private state volumes. Do not mix participating and
non-participating coordinators or replace a mount with a pending request. Direct Docker and
other tenants do not participate in this protocol.

For pool apply, configure the mount on the coordinator and participating runners after
stopping opaque intake and draining those jobs, including in-flight starts. Use a separate
persistent directory per engine. A configured pool reserves every eligible engine before
accepting opaque Compose intake, and the pinned engine before accepting Forgejo intake.
A timeout is retryable but does not release an unanswered reservation. An unconfigured pool
cannot apply.

`wrq images prune --base-images --yes` applies on the selected engine in batches of at
most four versions. It refuses if live jobs have unknown image references or local build
settlement is unconfirmed, even after cancellation. Confirmed removals and skips are
reported even if a later batch or acknowledgement fails. While a batch is outstanding,
opaque intake for that engine is deferred; retry a refused submission. Model jobs can continue.
`--min-age` applies only to unlabelled adoption.

Apply names the held `pool-*` or `build-work-*` record, which can block pruning across
restarts. Prefer normal release on positive runner evidence. To clear an ambiguous record,
stop opaque intake and drain or cancel all live Compose and Forgejo jobs, including queued jobs.
In a pool this drain is pool-wide: distinct runner names do not prove distinct engines. Verify on
the selected engine that no build is in flight and nothing running names the versions. Check other engine
writers too; if you cannot establish quiescence, do not clear. Then run
`wrq images prune --host <name> --clear-intake <full-record-name>`. For `pool-*`, select the
runner that owns the record. The command refuses detected in-flight work or running jobs that
could name the versions, and keeps a timestamped clearance record. It deletes no images. The
closed pool epoch rejects delayed work, and the coordinator retires its binding on the next
successful release reply. If the clearance reply is lost, the outcome is unknown: check the
record on the selected engine before retrying or resuming intake. `--clear-fence` still clears only prune batches (`batch-*`).

If a request has an unknown outcome, use its printed request ID to identify the batch
(`ID-1`, `ID-2`, and so on) in the selected engine's `batch-*` records. Only clear an
unreleased batch. Before running `wrq images prune --host <name> --clear-fence <batch-id>`,
verify on that host that the engine
is no longer processing a removal for the request. A disconnected client or an image listing
is not evidence. If completion cannot be established, stop intake and restart the engine
serving that request to ensure the old removal can no longer run; then clear the fence.
Never clear while a removal might still be running.

`wrq images prune --dry-run` also lists unlabelled image names beginning `wrq-` or matching
`ruex-ci-<pid>-<timestamp>-job*`, and Docker-reported dangling images, with their creation age.
Dangling entries also show size. The inventory is available even if the managed preview refuses
for missing records. `wrq images prune --adopt-unlabelled --preview-file./preview.json` displays
the eligible images and creates a new mode-0600 file containing their identities, names and policy;
it refuses to overwrite an existing file. To approve that exact set, run `wrq images prune
--adopt-unlabelled --yes --from-preview./preview.json`. Keep the preview file private and do not
edit it. The default minimum age is 24 hours; override it with, for example, `--min-age 48h` on
both commands. Add `--dangling` on both commands to include dangling images; a policy mismatch is
refused. wrq reinspects the approved identities and only removes unlabelled, unused, old enough
matching images; all tags must match, and dangling images must still appear in Docker's dangling
listing. Images that appeared or became eligible after the preview are never removed. Failed
removals are reported and do not stop the rest. Managed-image removal with `--yes` alone remains
unavailable.

For a pool, add `--host <name>` to the dry run or preview command when there is more than one
host; a single host is selected automatically. Inventory and the managed plan come from that host's
runner, not the coordinator's engine. The preview records its host, and `--yes --from-preview`
routes only to that host; an explicitly supplied `--host` must match it. The runner verifies its
own host before removing anything, so a remapped endpoint is refused. Unknown hosts are refused
with the available names. Older runners without the necessary operations report `unsupported`.

The `[tools] max_size` host setting defaults to `40GiB`. The install script refuses a cold install when the shared tools volume exceeds this cap; a warm run is never refused by the cap. The cap is captured when the job is admitted. The volume is persistent and `just docker-clean` leaves it alone. To drop it on the host, run `docker volume rm wrq-tools`; Docker refuses while a container mounts it, and the next job pays a cold install.
See [tools volume isolation](tools-volume-isolation.md) for project selection and rollout.

For a Forgejo workflow on a foreign image, the one-job's filtering socket adds the runner's
installer scripts read-only at `/opt/wrq/bin` when the container gets the shared tools volume.
A failure to supply the bind fails creation or start; there is no unmounted fallback. The socket
does not rewrite `run:` shells: each tool-using step selects its namespace with `WRQ_TOOLS_PROJECT`
and explicitly calls `/opt/wrq/bin/wrq-tools-exec` around its command, as
[`just/scripts/clippy-entry.sh`](../just/scripts/clippy-entry.sh) does with the bundled wrapper.
If the step installs tools, run `/opt/wrq/bin/wrq-tools-install` inside that command. Keep the
bundled entry on images that already provide it. The foreign image must supply the
[installer prerequisites](job-base-images.md#use-wrqs-tools-in-a-foreign-image); Forgejo does not
run the Compose prerequisite check.

| Size | CPUs | Memory | Time cap | Disk cap | May borrow general CPUs |
| --- | ---: | ---: | --- | ---: | --- |
| small | 4 | 15 GiB | 5 minutes | 20 GiB | no |
| medium | 8 | 30 GiB | 30 minutes | 60 GiB | no |
| big | 12 | 70 GiB | 3 hours | 150 GiB | no |

Container jobs use general CPUs first. The example's `[container] may_borrow_tla = true` and
`borrow_tla_max_cpus = 8` allow exclusive loans of idle TLA CPUs when the tests pool cannot admit a
job and no TLA or Quint job is queued. Pool members keep their existing shares and cpusets. The
settings default to false and zero; a zero cap lends nothing even when enabled. Borrowing is not
preempted: TLA or Quint work arriving while a borrower runs waits until it ends—typically minutes
for a gate, or up to the cap for a Forgejo CI job. The Hosts page names the container borrower in
the waiting reason and marks borrowed CPU ids. TLA and Quint do not borrow the tests pool's
CPUs. Running jobs keep their existing assignments until they end.
A TLA or Quint job takes its CPUs, memory, time cap and disk cap from its size; a container job declares its own,
up to the host's container cap.

The tests pool is always on. It uses `[cpus] general` (ids 16–31 in the example). Each service
in the pool gets the whole pool as its cpuset and a hard
quota of the job's declared CPUs, reduced by the service's own declared CPU cap if lower. Without
the [CPU quota helper](#install-the-cpu-quota-helper), these limits are per container only: a job
can use more than its declared CPUs. With the helper, the whole job also has a shared CPU quota.
Admission counts each job once, whatever its sidecars. Only with
`admit_by_history.cpu` off does admission limit the sum of declared CPUs to the pool's 16 CPUs.
A job that cannot join may instead borrow exclusive TLA CPUs under the cap; it is not a pool member.
Changing `[cpus] general` does not move running jobs. Drain before changing the CPU lists so the
old and new assignments do not overlap. Hosts with no general CPUs can run model jobs, but cannot
enable `lend_tla_as_pool`: there would be no general CPUs to move borrowers onto at reclaim.
On reload or restart, wrq keeps the last accepted config if the new file clears the general CPUs
while a borrower is still lent, even if the file turns lending off.
See [The tests pool](#the-tests-pool) for status labels.

### Host config cutover

On a host that previously ran without a tests pool, the upgrade activates the pool even if its
CPU lists do not change. Hold admission before upgrading and keep it held until all old
assignments on general CPUs are gone. Check for in-flight starts, running jobs and frozen jobs,
including TLA or Quint jobs that borrowed general CPUs. Drain or cancel those attempts on the
old build before switching; do not treat an empty drain view alone as proof that no assignments
remain. The new build retains old assignments but does not count them as pool shares.

Do not edit the deployed pve `host.toml` until the baked fallback build accepts the new shape.
The Manager makes this edit in the same deploy as the multi-forge cut: hold the queue,
verify no `ci-` job is running, and save the ledger and old `host.toml` together in the
[single deploy backup](#deploy-backup-retention). Remove these exact lines from the old file:

```toml
[pools.tests]
cpus = [16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31]
mode = "limit"
```

There are no replacement lines for the removed table. Keep the existing CPU declaration unchanged:

```toml
[cpus]
tla = [4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
general = [16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31]
```

The new build refuses `[pools.tests]`; the old build requires its `cpus` key for the deployed
admission settings. Roll back the file and the build together.

### Baseline before limit mode

On 2026-11-27 at about 13:06 UTC, before the Manager applies the pool to the live config, read
`/api/stats?window=7d` on pve running `0.1.0-1795777838`. Its seven-day selection is approximately
2026-11-20 13:06 to 2026-11-27 13:06 UTC. These are a baseline, not a prediction of limit-mode
performance:

| Figure | Result | Span and qualification |
| --- | ---: | --- |
| Reserved / used CPU-hours from samples | Not available | See the deployment note below. |
| CPU-bound share from allocation records | Not available | See the deployment note below. |
| Sample and allocation recording spans | Not available | See the deployment note below. |
| Ledger reserved / used CPU-hours | 959.96 / 659.16 | 1,661 metered attempts ending from 2026-11-21 10:31:22 to 2026-11-27 13:03:51 UTC; each counts its whole run, not a clipped interval. |
| Ledger CPU-bound share | 28.53% | Union of CPU-wait spans from 2026-11-21 10:31:35 to approximately 2026-11-27 13:06:10 UTC, divided by the seven-day selection (168 hours); approximately 2,119 jobs. See reconstruction caveat below. |
| `gate` wait, median / p95 | 319.661 / 1,556.358 s | 300 ended container attempts named `gate`, ending from 2026-11-26 22:40:23 to 2026-11-27 13:01:51 UTC, across projects including CI. |
| `test` wait, median / p95 | 1,419.351 / 3,736.803 s | 19 ended container attempts named `test`, ending from 2026-11-26 22:54:13 to 2026-11-27 11:36:44 UTC, across projects including CI. |
| Forgejo CI wait, median / p95 | 263.305 / 3,930.187 s | 53 started, ended CI jobs retained in `/api/jobs?all=1`, submitted 2026-11-26 22:19:23 UTC through the last ending 2026-11-27 13:03:51 UTC. Three ended CI jobs without a start are excluded. |

At collection time, the deployed runner predates the Stats metrics (!1037); sample and allocation spans appear once pve runs a build with them. The ledger totals above are not a substitute for those metric-derived figures. The ended-at bounds were recovered from the retained ledger and its pre-deploy copies, cross-checked against the captured ended-jobs list and Stats counts. CPU-wait coverage was reconstructed from those copies, clipped to the selection: the job count and last bound are approximate because some wait records changed after the Stats read; the reported percentage is the original Stats value. For CI, read each retained job's `attempt_started_ms` and `submitted_ms` from `/api/jobs/{id}` and subtract; the p95 linearly interpolates between adjacent sorted waits as Stats does. The CI and named rows overlap, and retained jobs do not establish a complete seven-day CI history.

### Gate measurements by CPU kind

On 2026-11-24, the same wrq gate from commit `ec51ae03` ran through the pve queue three times
per case, serially, using temporary job names `bench-perf` and `bench-eff` with host policies
`require-performance` and `require-efficiency`. Each declaration matched `.wrq.toml`'s `gate`
(image, `command = ["gate"]`, 8 GiB memory, timeout, tools and volumes) except for its name and
CPU count. The entry uses four Cargo build jobs and four nextest threads in all cases: the 8-CPU
cases have a larger CPU grant, not more test threads. A fresh container target was built each time,
with the shared registry and sccache volumes in their existing state. The performance cases use
whole two-thread cores: four CPUs are two cores and eight CPUs are four cores; eight efficiency
CPUs are eight single-thread cores.

The submission commands used temporary, uncommitted job files: `WRQ_BIN=target/debug/wrq` followed by
`$WRQ_BIN submit -f tmp/690-4-bench-4.toml bench-perf`,
`$WRQ_BIN submit -f tmp/690-4-bench-8.toml bench-perf`, and
`$WRQ_BIN submit -f tmp/690-4-bench-8.toml bench-eff`; each returned job id was then passed to
`$WRQ_BIN wait <id>`. The attempt's recorded end minus start is the wall time, so queue wait is
excluded. `wrq queue status` and the host record were read before and after each run. The host
record was read using `curl -sS --max-time 10 --resolve wrq.pve.local:443:192.168.2.3
https://wrq.pve.local/api/hosts`. Actual admitted IDs were checked against that record's topology.
All nine gates passed with 1,735 tests each.

| Job | Kind | CPUs granted (ids) | Run 1 wall s | Run 2 wall s | Run 3 wall s | Median s |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| `bench-perf` | performance | 4 (4–7) | 186.398 | 184.332 | 182.449 | 184.332 |
| `bench-perf` | performance | 8 (4–11) | 161.197 | 158.316 | 159.366 | 159.366 |
| `bench-eff` | efficiency | 8 (16–23) | 200.633 | 201.381 | 201.150 | 201.150 |

These are **mixed-load measurements**, not a controlled idle-host comparison. The boundary
snapshots for performance/8 run 1 saw 0 other running wrq jobs and 0 other CPUs held at its start,
and 1 other running wrq job holding 4 CPUs at its end (non-idle); free memory was 120 GiB and
112 GiB respectively. Every other run saw 0 other running wrq jobs, 0 other CPUs held and 120 GiB
free at both boundaries (idle by that check). The host record did not provide its optional load
fraction. These boundary observations do not rule out other host or VM load during a run. The
8-CPU performance median was 41.784 seconds lower than the 8-CPU efficiency median; this small,
mixed-load sample does not establish an idle-only difference or decide the job split.

The gate's own step durations below are seconds, in this order: lock, openspec, no-docker,
web-inputs, api-generated, api-fresh, checks, clippy, compile-and-test, crap, coverage, doc.
They are the integer seconds reported by the gate and do not include admission or queue wait.

| Case | Run 1 step seconds | Run 2 step seconds | Run 3 step seconds |
| --- | --- | --- | --- |
| performance, 4 CPUs | 0/0/1/0/0/9/50/15/100/4/0/6 | 0/0/1/0/0/8/50/14/100/4/0/5 | 0/0/0/0/0/9/50/14/97/5/0/5 |
| performance, 8 CPUs | 0/1/0/0/0/8/49/11/82/3/0/6 | 0/0/1/0/0/8/49/11/80/3/0/5 | 0/0/1/0/0/8/49/11/81/2/0/5 |
| efficiency, 8 CPUs | 1/0/0/0/0/13/54/18/101/3/0/9 | 0/0/1/0/0/12/54/18/102/3/0/9 | 1/0/0/0/0/13/54/18/102/3/0/8 |

### The tests pool

How the example places jobs with the tests pool; the Manager applies the live config separately:

| Job | CPUs it runs on | How it gets CPU |
| --- | --- | --- |
| TLA and Quint | ids of their own from 4–15 | pinned (`cpu_ids` lists them) |
| Container jobs in the pool | the pool, ids 16–31 | hard CPU quota |
| Container borrowers | exclusive idle TLA ids, under the cap | pinned, outside the pool |

- **CPU quota.** Each container gets a hard quota of the declared CPUs, or its own lower cap.
  Without the [CPU quota helper](#install-the-cpu-quota-helper), a job with a busy sidecar can
  exceed its declared CPUs. The helper adds a shared quota for the whole job.
- **CPU admission.** With `admit_by_history.cpu` off, two 8-CPU jobs fill this 16-CPU pool.
  With it on, admission counts each
  job's measured demand, or its live use if higher for a running job, capped at its declared CPUs.
  The optional `admit_by_history.cpu_profile` uses a CPU usage profile instead. The running jobs'
  declared CPUs can then add up to more than the pool's size. Either way, `limit N CPUs` shows the
  job's declared CPU quota, not what admission counts. A job that does not fit may borrow TLA CPUs
  if eligible, otherwise it waits.

**Reading the page and `wrq status`.** A 4-CPU job shows `pool limit 4 CPUs` in `wrq status`
and `pve · pool, limit 4 CPUs` in its slot on the page. The limit is the job's quota, not a fraction of the pool.
For older records this is the CPU declaration, not a measurement of the limit the engine applied.
The Hosts page keeps one row for each run of TLA ids and shows the pool as one block,
`tests pool 16–31: 12 of 16 CPUs declared · 0 overbooked`, with a row for each test in it.
A test that cannot be admitted waits with the ledger's reason, `the tests pool (12 of 16 CPUs admitted)`. In the
JSON, a pool job has `cpu_ids` empty and `admitted.pool_size` set; the host record has `tests_pool` (its `cpus`,
`size`, `used` and `jobs`) and `free_cpus` leaves the pool's ids out (what is free in the pool is `size`
less `used`). The Stats page compares the CPU a job used with what it declared.
The Hosts page shows available lent TLA CPUs as one lent pool block, even with no borrowers, with each borrower marked.

**Proving it on a Docker.** `crates/wrq-runner/tests/support/docker_tests_pool_e2e.rs` starts real containers
on a local Docker (not pve; it is in the `e2e` set, which the gate never starts, and its tests are `#[ignore]`d as
well): a pool job gets the pool's cpuset and a hard CPU quota, and a job pinned to CPU 0 keeps it.
Run it by hand on a machine with 6 or more CPUs and cgroup v2:
`just e2e --run-ignored only -E 'test(docker_tests_pool)'`.

### Aging memory reservations

Add an `[admission]` table to a host's config to protect older jobs from skip-ahead. The table accepts `reserve_after = "30m"` and `reserve_max = "2h"` (both defaults). Past `reserve_after`, a job that can fit its CPUs and waits only for memory reserves on that host. Later jobs on the same home CPU side wait, as do later jobs on the other side with fewer CPUs that would take memory it needs. The queue shows `held for <job>: needs N GiB, M free`. Running jobs finish normally. The reservation ends when the job is admitted or `reserve_max` after the hold starts; it cannot renew for that queue entry on that host. Leave the table out to keep ordinary skip-ahead.

### Container memory cap

The example sets `[container] memory_cap = "8GiB"` (,
decided 2026-11-18). A declaration is reserved for the whole run, and over 1,000 finished jobs they declared
far more than they used (`test` 8 GiB for a 1.3 GiB peak, `cover` 22 GiB for 5.6 GiB), which left the
120 GiB usable idle while jobs waited for "memory". The cap applies to jobs admitted to the tests or lent pool.
To set a separate cap for container jobs on exclusive CPU ids, including borrowed ids, put
`exclusive_container_memory_cap_mib = 65536` (64 GiB) at the top level before the TOML tables. If omitted,
exclusive jobs use the same cap as pool jobs. A clamped job reserves the applicable cap as its quota,
which all its services share; it still waits if there is not enough free memory. `wrq status` and the
page name the applicable cap. A job file cannot override it; to raise a cap, edit the host config and
run `wrq reload`. TLA and Quint jobs, sized by `[sizes]`, are never subject to these caps.
To leave performance CPUs to other VMs, remove their ids from `general`.
After editing the file in the config volume, run `wrq reload` (or send the runner SIGHUP): the ledger
takes the new sizes, CPU lists and `may_borrow` for the jobs admitted afterwards, and no running job is
touched. A file that does not parse, or breaks a rule above, is refused with the line or the rule and
the running config stays; `wrq reload` exits 64 and prints the reason, and a SIGHUP logs it.
`GET /api/config` shows the reloaded config; its `loaded_ms` still names the start.
Existing attempts retain their assignments, so drain affected jobs before
shrinking the lists or usable memory.

The example has no `[tla]` engine identities. TLA and Quint submissions are refused
(`host has no engine identity configured for the selected checker`, exit 64) without
`tlx_rev` and `jar_version`, and they change with every engine pin move, so a hand-written
copy goes stale and silently changes cache ids. `just runner-up` therefore computes them from the
repo's pins (`just/deps/tlx.rev` and `docker.compose/jars.sha256`; `jar_version` is the same value
`wrq_core::jar_version` gives, stated in [TLA.md](../docker.compose/TLA.md)), adds them to the
`[tla]` table of the config it loads into the volume (the table is created when the file has
none) and prints them. It refuses, before touching the Docker host, when a pin file is missing,
and when your config sets either key itself. Your own `[tla]` settings, such as `history_factor`,
stay. The Quint pin (`just/deps/quint.rev`, with `just/deps/apalache.version`) needs no key: the client carries it
into the identity. To see the values without starting a runner, run `bash just/scripts/engine-identity.sh`.
After a pin moves, run `just runner-up` again and restart the unit (see below) to load the new values.

The example keeps `allow_privileged = false`. Privileged Compose services also
need a declaration for that service in the job file; see
[privileged jobs](privileged-jobs.md) for both consents and their limits.

### Project base images

A project can [declare its own base image](job-base-images.md) with `tools = false`
or [use wrq's shared tools](job-base-images.md#use-wrqs-tools-in-a-foreign-image)
with `tools = true`. The selected host builds missing versions before admission using
its `[build]` CPU and memory quota, with no build timer. Waiters hold no job quota.

A new build publishes `localhost/<name>:current` for Forgejo only if the tag is absent or
its image has `wrq.managed=true` and `wrq.alias.project` matches the submitting repository's
Git-origin identity. A manual, unowned, or other repository's tag stays unchanged; the
submitting job shows a diagnostic and its build log records the warning. The versioned image remains available. Use distinct names across
projects and do not manually retag an alias while wrq is publishing it.

The client-supplied owner identity prevents accidental collisions between cooperating clients;
it does not authenticate clients or stop deliberate impersonation.

Only one runner publishes aliases per Docker engine. A second runner builds versions but
reports that it cannot publish. The process-held alias locks release on exit, so a runner
restarted or replaced with the same state needs no manual handover. If the publisher's state
is lost or replaced, first ensure the old publisher cannot publish again, then run
`docker volume rm wrq-base-image-alias-publisher` against that engine to clear its claim.

### One quota per container job

A container job declares its `cpus`, `memory` and `timeout` once (,
decided 2026-11-18). Its main service and each sidecar (such as a database or cache) use that
quota unless a sidecar declares a lower cap. The job reserves its quota on a host, never a sum, and
the memory cap above clamps the quota.

- **CPUs.** For a job with ids of its own (TLA and Quint), the override pins every container to all the job's CPU
  ids, so they share those CPUs by construction. In the [tests pool](#the-tests-pool), every container gets the
  pool as its cpuset and a hard CPU quota: the job's declared CPUs or a lower cap declared by that sidecar.
  This quota limits each container separately. With the [CPU quota helper](#install-the-cpu-quota-helper)
  enabled, the kernel also caps all the job's containers together at its declared CPUs, including Forgejo tasks.
  The meter still shows actual usage; short samples can straddle quota periods.
- **Memory.** The generated Compose override sets `mem_limit` for every service to the job's admitted
  memory quota (or a smaller declared sidecar cap). The runtime applies this as the container's
  `--memory` limit: on cgroup v2 the kernel holds each container at its own limit, including a job
  with only one container. At the limit it reclaims clean file cache before an allocation needs an
  OOM kill; clean cache alone is not a reason to kill the container. With the updated
  [quota helper](#install-the-cpu-quota-helper), the kernel also caps all containers together at the
  job's admitted memory. The kernel limits are separate from wrq's sampled shared-quota watch.
  At each sample wrq sums `anon`, `shmem`,
  `kernel` less `slab_reclaimable`, `file_dirty` and `file_writeback` from each container's cgroup
  `memory.stat`. Clean active and inactive file cache is reclaimable and is not counted. If a required
  field cannot be read, including when `memory.stat` is unreadable, wrq uses `memory.current` less
  `inactive_file` for that container instead (or current alone if inactive is unavailable).
  When the sum passes the quota, even for one container, wrq stops the job and ends it `oom`, naming the quota,
  counted memory, excluded file cache, largest container, and each available container's usage and anon, file and
  current memory. If a quota field was unreadable it says "includes fallback usage"; if the excluded cache cannot
  be determined for every reading, it says "file cache unavailable". A kernel OOM instead reports last sampled
  container readings when available, not measurements at the kill. Without a kernel group cap,
  the containers can collectively hold more than the quota between samples; each is still held at its
  own limit. The samples are read-only (see [Where the usage numbers come from](#where-the-usage-numbers-come-from)).
- **The job page** shows one CPU meter and one Memory meter for the whole job, each against the quota, adds a line
  naming the sidecars that share it, and under an `oom` ending shows the reason above.
- **Old job files.** A sidecar's `cpus` or `memory`, when present, is a cap inside the quota, never an addition
  to it, and a file without them is valid.

#### Install the CPU quota helper

The owner performs this rollout on pve as the Podman account. It requires systemd, cgroup v2,
Python 3.10 or later, Linux pidfds and the systemd cgroup driver. The helper uses `/usr/bin/podman`
against the same local container store as the runner's Podman socket, and recognizes the packaged
`/usr/bin/conmon`. It does not expose the user systemd bus or
make the host cgroup mount writable in the runner. Hold admission and let existing jobs end before
switching. Keep the drop-in disabled until the host helper, intended runner build, and every
eligible runner fallback contain the fix. This includes the baked image binary: a
volume-only deploy does not replace it. With the unit stopped, move any unfixed volume versions
out of `versions/` while preserving them for rollback, and use a fixed runner image as described in
[Deploy the launcher in the image](#deploy-the-launcher-in-the-image). If you cannot rule out an
unfixed fallback, leave the drop-in disabled.

Once those conditions hold, install from the release checkout on pve:

```sh
install -D -m 0644 examples/mgr-host/wrq-cpu-quota.socket ~/.config/systemd/user/wrq-cpu-quota.socket
install -D -m 0644 examples/mgr-host/wrq-cpu-quota.service ~/.config/systemd/user/wrq-cpu-quota.service
systemctl --user daemon-reload
systemctl --user enable --now wrq-cpu-quota.socket
mkdir -p ~/.config/containers/systemd/wrq-runner.container.d
printf '[Container]\nVolume=%s/wrq-cpu-quota:/run/wrq-cpu-quota:ro\nEnvironment=WRQ_CPU_QUOTA_SOCKET=/run/wrq-cpu-quota/control.sock\n' \
  "$XDG_RUNTIME_DIR" > ~/.config/containers/systemd/wrq-runner.container.d/20-cpu-quota.conf
systemctl --user daemon-reload
just runner-restart
```

If a helper service was already running, restart it after installing the new script. Before
releasing the hold, use `wrq version --runner` to verify that the actual running build contains
 and has reached `service up`; the intended build may not have been selected. Keep unfixed
builds ineligible while the drop-in is enabled. A configured helper that refuses or fails to verify
the kernel CPU quota stops the attempt from starting., switch the runner first, then
reinstall the helper script as above and restart `wrq-cpu-quota.service` as the Podman account.
Keep admission held until both are updated; a runner switch alone does not replace the host helper.
The new runner requests `retire`, which an old helper refuses without touching the slice. There is
no fallback to `remove`. Saved markers stay pending until the updated helper acknowledges them;
placement-lease settlement also waits if the old helper is still installed.

After Docker cleanup, the coordinator frees an ordinary attempt's CPU and memory grant. The runner
keeps the slice marker and retries quota removal independently, with a delay of 1 to 60 seconds.
The helper signals an owned slice's lingering `conmon` only if the local Podman store confirms its
container no longer exists. It never signals unknown processes or the conmon of an existing container,
and stops the slice only once the cgroup reports empty. A pending removal log names the slice, time
spent and the processes when reported by the helper. For other refusals, see
`journalctl --user -u wrq-cpu-quota.service`. Placement-lease settlement still waits for the helper.

For the group memory cap, deploy the runner first, then reinstall the helper script as above
and restart `wrq-cpu-quota.service` as the Podman account. New attempts request `MemoryMax` on
that same slice before starting containers; each container keeps its own `mem_limit`. A CPU-only
helper refuses the request without writing a limit. The updated helper clears `MemoryMax` and
checks that `memory.max` is `max` or absent if the requested limit cannot be verified. On either
safe refusal the runner logs `group memory cap not verified` and starts the job with its existing
per-container limits. If the helper cannot confirm the reset or its reply is lost, the attempt
ends without starting containers. Check the helper journal for the reason. To verify a live
attempt, take its slice name from `docker inspect --format '{{.HostConfig.CgroupParent}}' <container>`
and read `memory.max` under `/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value <slice>)`
on the host; it should equal the job's admitted memory in bytes.

Without the drop-in, new attempts use per-container limits. To roll back, hold admission and let
quota-managed attempts finish. Prefer to let the helper retire their slices before disabling it.
Remove `20-cpu-quota.conf`, reload and restart `wrq-runner.service`, then
`systemctl --user disable --now wrq-cpu-quota.socket` and stop `wrq-cpu-quota.service`. A runner
with the fix starts without the socket even with saved quota state. As each ended attempt
cleans up, it logs and clears any remaining slice record without stopping the host slice. Check
those logs and arrange host cleanup of any named leftover slices before releasing admission.
If rolling back the runner binary too, first let the fixed runner finish quota cleanup so the older
binary does not have to handle pending removals.

On a disposable local Podman host with the helper installed, set `WRQ_E2E_CPU_QUOTA=1`, point
`WRQ_CPU_QUOTA_SOCKET` at the helper socket, and set `WRQ_E2E_QUOTA_CPUS` to a comma-separated
list of more than eight usable CPU IDs. Then run
`just e2e --run-ignored all --success-output immediate -E 'test(e2e_four_busy_services_share_eight_cpus)'`
with the disposable local context.

#### Live evidence: a gate reading many files

The Manager can check an already-running, file-reading gate on pve without starting a container or
changing it. Run these from a machine whose `pve` Docker context and `wrq` client reach that runner;
replace `JOB_ID` with the full id from the first command, and keep the same id throughout. The
cgroup disappears when the container ends, so take the readings while it runs. These are snapshots;
repeat step 3 while the gate reads files and retain the outputs with the gate's result.

1. Find the running gate and set its full job id:

   ```sh
   wrq status --all --json | jq '.[] | select(.phase == "Running") | {id, name, phase, attempt}'
   JOB_ID='REPLACE_WITH_FULL_JOB_ID'
   ```

2. List the running containers bearing that job label, then copy the **full** id of the file-reading
   service (not its sidecar) into `CONTAINER_ID`. Inspect the applied memory limit in bytes:

   ```sh
   docker --context pve ps --no-trunc --filter "label=wrq.job=$JOB_ID" --format '{{.ID}} {{.Names}}'
   CONTAINER_ID='REPLACE_WITH_FULL_CONTAINER_ID'
   docker --context pve inspect --format '{{.HostConfig.Memory}}' "$CONTAINER_ID"
   docker --context pve exec wrq-runner find /host-cgroup -type d \( -name "docker-$CONTAINER_ID.scope" -o -name "libpod-$CONTAINER_ID.scope" -o -name "$CONTAINER_ID" \) -print
   ```

   Copy the matching path printed by `find` into `CGROUP`. No path means the group or the read-only
   host cgroup mount is not available to the runner; do not treat that as a zero reading.

3. Read that group's current memory, limit, events and statistics through the runner's read-only mount:

   ```sh
   CGROUP='REPLACE_WITH_PRINTED_CGROUP_PATH'
   docker --context pve exec wrq-runner cat "$CGROUP/memory.current" "$CGROUP/memory.max" "$CGROUP/memory.events" "$CGROUP/memory.stat"
   ```

   Compare `anon`, `file`, `active_file`, `inactive_file`, `file_dirty` and `file_writeback` across
   snapshots, and the `max`, `oom` and `oom_kill` counters in `memory.events`. A large active file
   figure alone is cache, not proof of an OOM. Evidence of reclaim needs successive readings near
   the limit and the gate's result; one snapshot does not prove it.

4. Read the job record, including after the gate ends:

   ```sh
   wrq status --all --json | jq --arg id "$JOB_ID" '.[] | select(.id == $id) | {id, phase, outcome, oom_reason:.attempt.oom_reason}'
   ```

   A quota-watch OOM has the reason described above. A positive `oom_kill` counter is kernel OOM
   evidence, distinct from the watch's reason. Record the snapshots and final outcome together;
   neither an absent reason nor an absent cgroup after cleanup alone proves a kernel kill.

A job file that needs no split reads:

```toml
[jobs.gate]
kind = "container"
cpus = 8
memory = "8g"
timeout = "45m"
compose = "docker.compose/ci.yml"
service = "job"
command = ["gate"]

[jobs.gate.sidecars.db] # the sidecar is named and declares nothing
```

## Start the runner with rootless Podman

Use the dedicated, unprivileged runner account on the Linux guest. It needs
rootless Podman with cgroup v2 CPU/cpuset and memory delegation, subordinate uid/gid
ranges, and a user systemd session. Verify that limits actually apply during.
Enable its API socket and have the administrator enable lingering for this account
so its user services survive logout and reboot:

```sh
systemctl --user enable --now podman.socket
loginctl enable-linger "$USER"
```

From the Mac, build the pinned CI image first as described in [CI on pve](../just/README.md),
then build and start the runner from the desired checkout. Docker, just and Python 3.11 or
newer (for `tomllib`) are needed on the Mac; `runner-up` reads the host config with Python
whether or not scratch storage is configured. The image uses the CI image for both stages and includes
the real Docker CLI, Compose, GNU `timeout` and `df`. Jobs are sibling containers on
the account's Podman service.

Rootless Podman has no BuildKit. Set `DOCKER_BUILDKIT=0` and `COMPOSE_BAKE=false`
in the runner container's environment; otherwise Compose builds can fail resolving
source metadata with `dial tcp [::1]:80`.

```sh
just runner-image 1
export WRQ_RUNNER_IMAGE=localhost/wrq-runner:1
export WRQ_RUNNER_CONFIG=./host-pve.toml # your copy with the forge header matching the build
just runner-up # writes the Quadlet unit; prints the systemctl command to run on pve
docker --context pve logs wrq-runner
docker --context pve exec wrq-runner docker info
docker --context pve exec wrq-runner docker compose version
```

The [Podman API instructions](https://docs.podman.io/en/latest/markdown/podman-system-service.1.html)
describe the rootless socket, socket mounting and `label=disable`. Keep access
through the account's Unix socket and SSH. The runner uses the Docker CLI's
`dial-stdio` for framed logs. The recipes and the client use the machine's `wrq` Docker
context (default `pve`; see "Read status"); `WRQ_CI_DOCKER_CONTEXT` is a deprecated alias of
`WRQ_CONTEXT`, and `WRQ_CI_SOCKET` selects another socket for the runner (no recipe's container gets one).
The image build uses `WRQ_CI_CPUS` (default 4), `WRQ_CI_MEMORY` (default 8g) and `WRQ_CI_CPUSET` (default `16-31`, pve's `general` ids; `--cpuset-cpus`). The `gate`, `test` and `clippy` jobs use `wrq-job:current`, install locked tools on the shared volume and are admitted by wrq's queue and host config (at most 3 jobs at a time on pve). `WRQ_CI_VIA=script` is refused for these jobs; `ci-run.sh` remains for image and pin operations.
`runner-up` loads the selected config into the `wrq-config` named volume each time;
it defaults to the example. State stays in the `wrq-state` named volume. Both
volumes and the container carry the `wrq.runner` label (the container name). The image tag must be new.

### Tools in a declared foreign image

For container jobs that cannot inherit the generic image, use the
[declared-image tools interface](job-base-images.md#use-wrqs-tools-in-a-foreign-image).
The runner binds the scripts from its own version read-only, using an engine-visible
path in its attempt storage; keep that storage mounted when running wrq in a container.
An incompatible image is refused before Compose starts it. If the prerequisite probe's
removal cannot be confirmed, the reservation stays held until boot-change cleanup can
settle it. Inheriting the generic image remains the simpler route.

### Roll out the generic job image

Before an image build that uses the configured job image, `wrq-job:current`, or the runner's pinned content tag in `FROM`, the runner checks that reference in the build engine's local image store. The build log records the store, the written and resolved references, and whether they were found. If `current` disappears, the runner restores only the image named by `localhost/wrq-job:selected` on the same engine. Without that selection it never guesses from previous builds or content tags. Registry-backed configured images keep their ordinary pull behavior. If the requested image is still absent, the job ends with `base image <reference> is not in the image store` without trying a registry pull; restore the image on the runner's engine. A failed build's last available output lines appear in both its job log and its error outcome (`wrq ls`).

Do not move `wrq-job:current` first. Record the old content tag for rollback and keep it on the host.

1. From the candidate checkout, run `just ci image --build-only` on the configured host. It builds the
   pinned content tag without moving `current`. Read the candidate tag with
   `bash just/scripts/ci-pins.sh --job-image-tag`. Do not use bare `just ci image` for a rollout: it moves
   `current` as part of the build.
2. On Linux/amd64 with `rustup`, Python 3.11+, GNU `timeout` and access to the Rust distribution server,
   run `just e2e-rust-components /path/to/ruex/mise.lock` from the wrq candidate checkout. Use the locks
   from the two gate checkouts. This required check installs the Rust versions, components and targets
   named by both locks in a disposable tools directory, not pve's shared tools volume. It takes about
   75 seconds on a fast link, outside the gate's per-test limit.
3. Run one gate of **each** project against `wrq-job:<content-tag>` before promoting. In each checkout,
   copy `.wrq.toml` to `tmp/candidate.wrq.toml`. In wrq's copy, add
   `env = { CI_BASE_IMAGE = "wrq-job:<content-tag>" }` to `[jobs.gate]`. In ruex's copy, change only
   `RUEX_CI_IMAGE` in the gate's existing `env` and keep the nightly in the lock. Run
   `wrq run -f tmp/candidate.wrq.toml gate` in each checkout. Confirm both jobs installed their tools and passed
   with the candidate. Do not edit the Dockerfile, production job files or workflows.
4. After all checks pass, hold the queue and let in-flight image builds settle. Promote with
   `just ci image --promote <content-tag>`; roll back with the same command and the old content tag.
   The command records `selected` before moving both spellings of `current`. Do not move `current` with a raw tag command.
   For an existing installation, initialize `selected` without changing images by promoting the retained content tag
   whose image ID already matches both spellings of `current` (if they disagree, keep the queue held and decide which image to use).
   Compare all three IDs with `docker --context pve image inspect --format '{{.Id}} {{json.RepoTags}}' localhost/wrq-job:selected localhost/wrq-job:current wrq-job:current`.
   After an interruption, a missing or different `current` means promotion is incomplete: rerun `--promote` with the
   content tag matching `selected` (or deliberately select the rollback tag), check the IDs again, then release the queue.
   `just ci pins` checks the pin against `current`, not the recorded selection.
   Across the namespace cutover, [restore matching entries and mounts as well](tools-volume-isolation.md#roll-back-across-this-cutover).

What carries which labels, so a Docker UI (`docker ps`, arcane) says what each object is:

| Object | Labels |
| --- | --- |
| Runner image and runner container | `org.opencontainers.image.title` (`wrq runner`), `.description` (`wrq coordinator and runner for <host>`), `.source` (`https://git.pve.local/sergey/wrq`, replacing the Rust base image's), `.revision` (the build's full commit), `.version` (the image tag), `.created` (RFC 3339); `wrq.host` (`WRQ_RUNNER_HOST`, default `pve`), so `docker ps --filter label=wrq.host=pve` lists them; and the bookkeeping `wrq.managed`, `wrq.component`, `wrq.runner`, `wrq.created` and, on the image, `wrq.pin` |
| Job container | `wrq.job` (the full job id), `wrq.kind` (`container`, `tla`, `quint`), `wrq.name` (the job's name), `wrq.source` (the project name), `wrq.host`, `wrq.runner` and the bookkeeping labels |
| Job network and volume | `wrq.job`, `wrq.host`, `wrq.runner` and the bookkeeping labels |

A job's compose project is named `wrq-<first 8 characters of the job id>` (`-<n>` for attempt number `n` from 1 on, so the second attempt is `-1`), so
`docker ps` shows `wrq-0ba85a57-job-1`; its network is `wrq-0ba85a57-default`, its volumes
`wrq-0ba85a57-<volume>` and a built image `wrq-0ba85a57-<service>:built`. The name has no host name: a
runner's resources are told apart by the `wrq.runner` label, and every sweep selects by label, never by
name. The runner takes the name by creating a volume of that name (labelled like the job's other resources and
removed with them) and reading the volume's labels back: when another job, or another runner on the Docker
host, already has the eight characters, the prefix grows by one. The full job id stays in `wrq.job`.

`just runner-image` refuses an image that still has a `rust-lang` label.

Each runner also has an instance id: random, made at its first start and kept in its state
directory (`attempts/runner-id`, so it survives a restart). The runner puts it on every job
resource it creates as `wrq.runner=<id>`, and its startup sweep and periodic maintenance remove
only orphans that carry it. Two runners on one Docker host therefore no longer remove each
other's job resources, but they should still have distinct `--host` names: the ledger and
status work per host name. A resource a runner created before it had an id (no `wrq.runner`) is
never swept; `just docker-clean` removes it when it is old. Do not copy a state directory to a
second runner, or the two share an id.

The runner names a Forgejo task's volumes at random (`<16 characters>` and `<same>-env`) and Docker creates
them unlabelled, so they carry no wrq label. wrq labels the task's containers instead
(`wrq.component=ci-task`, `wrq.job=<ci job id>`, `wrq.runner=<instance id>`; the job, service and docker-action containers, not the `uses: docker://` step container, which lacks those cleanup labels but gets `wrq.ci.task-owner` from the filtering socket): find a task's
containers with `docker ps -a --filter label=wrq.component=ci-task`, and its volumes in their
`Mounts` (`docker inspect <container>`). When the one-job ends, cleanup removes the labelled containers (and a `docker://` step container by name and network).
It retains unlabelled task volumes: neither their names nor Docker's creation timestamps prove the current volume is the one the task mounted. When the task may remain claimed,
the job log names retained volumes, with their creation times and last known mounting containers.
The task containers also carry the known `wrq.source.repo_id`, `wrq.source.project`,
`wrq.source.commit`, `wrq.source.run` and `wrq.name` at start. The project can be `repo-<id>`;
unknown fields are omitted, and later resolution updates the record and pages, not those labels.
A known workflow id at admission is labelled `wrq.source.workflow` and groups figures by repository,
workflow and job, never branch. If it is unavailable, the job starts without that label or a figures
key and counts at its declared CPUs. In the tests pool the task containers get the pool's
cpuset and the CI profile's CPU quota. CI quota control and sampling exclude the `uses: docker://` step container, but CPU moves include it. These source labels do not change the ownership labels cleanup uses.
Resources created before the first task container may remain; inspect leftovers before removing them.

Keep `/var/lib/wrq` durable: it contains SQLite, archives, job trees, attempt facts
and logs. Build the replacement image before stopping the runner. Before upgrading,
coordinate with clients to finish all foreground `wrq run` jobs, including queued
ones, and prevent new foreground submissions until the runner is back. Foreground
clients default to a 600-second reconnect window and the service to a 660-second lease grace. Renewals stay in
memory, and a restart gives every live foreground job a fresh lease window. Jobs submitted with
`wrq submit` do not own a foreground lease and can keep running as siblings.

With the replacement image already built and foreground jobs finished, set `WRQ_RUNNER_IMAGE` to the
new tag and run `just runner-up` to rewrite the unit. On pve, run `systemctl --user daemon-reload`,
then use the printed [guarded restart](#guarded-runner-restart) command to replace the container.
Both named volumes are kept. On SIGTERM the runner stops
placing work, waits at most 100 seconds for its in-flight calls, records on each running job
that the runner stopped, saves the ledger and exits 0; the jobs' containers are siblings and
keep running. The unit's `StopTimeout=300` (and `TimeoutStopSec=330`) is the grace period
systemd and Podman give it before SIGKILL, so the drain fits in it with a wide margin. A call
still running at the 100 seconds is left to the next start, which settles that job from its
files and Docker, as after a SIGKILL; a lock file or socket a killed runner left behind never
blocks that start. At the next start a marked job whose containers survived is adopted and
carries on; one whose containers are gone (a host stop) ends `error: interrupted by a runner
stop` (exit code 70, logs kept; a model check with a complete checkpoint becomes paused with
that reason). On a guest reboot, killed
container jobs end `error: interrupted by a host restart` (a model check with a complete checkpoint becomes paused with that reason); wrq never retries them automatically.

While the start reconciles (adopting the surviving containers, which takes seconds to tens of
seconds with a long history), the runner already answers: `wrq status` and `ls` print
`wrq: recovering: checking N running jobs against Docker …` on stderr with the ledger's jobs and exit 0,
the page shows a notice, and no job is admitted until it is done. A command that finds no answer at all (the
container is restarting) retries for `WRQ_RECONNECT_SECS` (default 600 s) and exits 69 only then, saying
`gave up after waiting N s`. Ordinary calls are bounded by `WRQ_CALL_SECS` (default 10 s);
the last call can extend beyond the reconnect window. A foreground `wrq run` job is cancelled if its lease is not
renewed before the coordinator's lease grace expires. The service uses the larger of its configured
`WRQ_RECONNECT_SECS` (default 660 s) and the window a new client declares, which includes time for
the submit reply, follow calls and polling around the reconnect window. The coordinator rejects a client-declared
window over 3,600 seconds or a window on a submission without a foreground lease. Older clients
use just the service's setting. `grace_left_secs`
in job status instead describes the host lost-contact grace, not the foreground lease.

### Check the runner's update branch

Add `[update]` to the combined coordinator and runner's host config to enable scheduled checks:

```toml
[update]
repository = "https://git.pve.local/sergey/wrq.git"
branch = "main"
token_file = "/etc/wrq/update.token"
gate_context = "gate/main" # default
interval_secs = 600 # default
```

The coordinator uses the same Forgejo metadata client and TLS trust as CI metadata lookup. Mount a
mode-0600 token file on the coordinator with read-only repository access (`read:repository`);
this is not the runner registration or a build checkout credential. The read-only check runs off
its queue loop and reports to the runner log. It does not build or apply anything.

Only the named status context for the exact head commit proves that the gate passed. The check
searches up to four status pages; unrelated combined success, a missing context, and unreadable
status all mean `gate unknown`. A newer head with no matching status remains unknown,
not green. A runner whose version has no full
`-g<sha>` suffix, including pve's current deployment, reports
`check failed: current runner commit is unknown`. See [Runner update API](#runner-update-api) for
manual checks, build requests, progress and the durable hold.

Before adding either automatic-update key, install and verify that the running version and
all startup fallbacks (including the runner image) can read both keys. A volume-only rollout
can leave older fallbacks that reject the host config even if `autoupdate = false`.
If an older version needs to start, remove both `autoupdate` and `autoupdate_max_failures`
from `[update]` in the mounted host config before restarting the unit. Omit both keys when
only scheduled checks are needed.

After the [main gate publisher](#publish-the-main-gate) has put `gate/main` on ten consecutive
merged heads, the owner may set `[update].autoupdate = true` and run `wrq reload` to enable
automatic builds of newer gate-green heads. A successful build uses the normal apply path at a
quiet moment: no job is starting or being admitted, no image build or prune apply is in flight,
and no Forgejo one-job is running or stopping. Other running jobs need not finish. A
schema-changing build stays staged for explicit operator confirmation.

`[update].autoupdate_max_failures` accepts positive integers and defaults to `3`.
After that many consecutive failed automatic updates, the runner continues checking
for newer heads but stops building and applying. A successful automatic apply, `wrq update unhold`,
or an accepted manual apply resets the streak. The Runner updates page and `wrq update status` report
why automation stopped or needs a person. `wrq update hold` takes precedence and skips scheduled
checks and automatic actions; it does not cancel a build or switch already started.

### Publish the main gate

The `.forgejo/workflows/gate-main.yml` workflow runs only for pushes to `main`. The publication
bound starts when the Forgejo Actions job starts, not at the merge. While the job is queued behind
wrq admission, it has not posted `gate/main`; the update check treats that as unknown, not green.
The first step posts pending before checkout, with a 15-second request timeout. A plain Git step
fetches the pushed SHA after pending, without preparing an external action. Checkout (5 minutes)
and the gate command (50 minutes) have separate deadlines inside the 60-minute job so that either
can fail or time out and still report failure. Success requires a passed gate on the exact pushed SHA.
A newer push cancels the older run, which can leave pending or no status. Neither counts as green,
and neither is copied to the next head.

Before relying on the publisher:

1. Deploy a runner that recognizes `priority-low`, and ensure it polls Jobs for `sergey/wrq`.
   The label sets the lowest ledger priority. wrq announces it alongside the usual profile
   labels unless the registration supplies its own labels; in that case add
   `priority-low:docker://wrq-job:current` to the registration. The job needs the `cpu-4` and
   `mem-8` labels and the allowed cache volumes `cargo-registry` and `sccache`.
2. Enable repository Actions. As operator, create a repository-scoped Forgejo token with
   `write:repository` for commit statuses on `sergey/wrq` only. Store it as the repository
   Actions secret `WRQ_GATE_STATUS_TOKEN`. Do not reuse the runner's read-only update or poll
   credential, or put the token in a log, ticket or message.
3. After merge and setup, open the workflow run for a real `main` push and inspect that exact
   SHA with `GET /api/v1/repos/sergey/wrq/commits/<sha>/status`. Confirm the `gate/main` context
   moves from pending to the gate's terminal state and links to that run. On a runner whose
   recorded commit differs from that SHA, `wrq update check` must agree (pending, green or red).
   If the first run preceded setup, rerun it on Forgejo; do not post a status by hand.
   Leave autoupdate off until the ten-head check above is complete and the owner enables it.

#### GitHub variant

The parallel `.github/workflows/gate-main.yml` uses the job's built-in `GITHUB_TOKEN` with
`permissions: contents: read, statuses: write`. The permission replaces the repository secret for
GitHub only. The repository owner must ensure the repository's Actions workflow-permissions
setting allows `statuses: write`; no separate status token or secret is needed.

Once GitHub Actions is set up, verify `gate/main` on the exact pushed SHA with
`GET /repos/<owner>/<repository>/commits/<sha>/statuses` on the GitHub API. Confirm pending and the
terminal result point to the workflow run. The Forgejo setup above stays in place until the move.

### Switching to a new version without stopping the container

A `wrq` binary placed in the `wrq-state` volume replaces the running one, with the container and its
jobs left alone. A version is `versions/<version>/wrq` under the state directory (`/var/lib/wrq`
in the container): a Linux binary, executable, with a `manifest.toml` beside it:

```toml
version = "0.1.0-1763500000" # the name of its directory
protocol = 4 # the protocol it speaks: what `wrq version --check` prints
ledger_schema = 3 # the ledger schema it writes, and can read and migrate up from
```

Versions compare by the numbers in their names, so `0.1.0-1763500000` is newer than `0.1.0` and
`0.10.0` newer than `0.9.0`. A `-g<full sha>` suffix records the build's commit and does not affect
ordering. New images report `<crate version>-g<full sha>`; legacy images report only the crate
version. `wrq reload` (or SIGHUP of
the runner) first checks the newest version above the running one: the manifest must name its
directory, its protocol must be the running one's or the next, its ledger schema must not be below
the ledger's, and its binary, run as `wrq version --check`, must answer within 10 s with the same
protocol and ledger schema and advertise cooperative handover support. The binary and manifest must
resolve inside their own version directory. A version that fails is **refused** (`wrq reload` exits 64 saying why),
and then nothing is changed, not even the host config read with it. Remove or fix the version and
reload again. The check runs inside the `reload` (and SIGHUP) handler, so if a candidate's binary
hangs the runner does not answer for up to 10 s.

Use this live switch path only when the running version writes the launcher handover record and the
replacement supports it. A predecessor without
that record, including pve's pre-watchdog runner, requires a unit restart instead. Do not use
`wrq reload` or SIGHUP to switch binaries from it. `just runner-deploy` enforces the
[restart-only rule](#restart-only-from-a-legacy-predecessor); stage the replacement and restart the
unit with the updated image as described below.

A version that passes is switched to: the runner stops placing work, finishes its in-flight calls,
records the stop on each running job and saves the ledger, exactly as on SIGTERM, and then `exec`s the
new binary in the same process, so the container does not stop. `wrq reload` can print
`host config reloaded; switching to version <v>`, but the switch can cut its first call: `lost the
coordinator, reconnecting` is normal, and a retry can answer only `host config reloaded` after the
switch. The new version starts as after a stop: it
checks the running jobs against Docker in parallel (up to eight at once by default), adopting the
containers that survived by their labels. `wrq status` says `recovering` and shows how many of the
running jobs have been checked; admission waits for reconciliation to finish. It takes over the
listening socket, so a request
made during the switch waits and is answered by the new version: a job submitted during a switch is
queued, not lost. The log says `wrq: running version <v>` at every start. The page is unreachable
for the seconds between the old version's last answer and the new one's first (the new one binds the
page's port again).

**Startup steps.** The service writes its current step to `startup.json` in the state directory.
Once the service answers, `wrq version --runner` shows the step, its start time, and a completed
count during migration and reconciliation. If the service cannot publish `service up`, startup
fails before the runner admits work.
Configured image recording runs after `service up`; `startup.log` and `wrq version --runner` report its progress and elapsed time separately.

**Rolling back.** The updated launcher watches each executable from spawn on host boot and unit
restart, including older volume versions and the image fallback. Older volume versions cannot be
selected by live reload: use a unit restart, where they may be selected under the launcher's deadlines.
Before draining for a supervised reload, the predecessor places a `handover-pending` marker on the
target. It appends the exec to `handover.json` atomically before removing that marker. If publication
fails, the predecessor exits without exec and the marker keeps the target ineligible on automatic
restart. After checking the error and fixing its cause, remove the marker to retry. The launcher
reads the journal in order even if it missed an intermediate start. The target includes the handover
ID in `startup.json`; a report left by the same PID from an earlier exec does not count.
A step change or increasing completed count renews the stall window
(`WRQ_READY_STALL_SECS`, default 120 seconds; `WRQ_READY_SECS` is the fallback setting). The independent
cap (`WRQ_READY_MAX_SECS`, default 1800 seconds) starts once per executable and is not renewed by
progress. A zero stall setting disables only the stall deadline; a zero overall cap leaves no startup
time. A legacy binary is ready on a successful local `version` reply for that version that does not
say Recovering; a probe cannot defer either deadline.

On timeout the launcher kills and reaps the child, writes the reason and last step (if known) to
`versions/<v>/failed`, and tries the next compatible version. The final image fallback is also watched;
if it times out, the launcher exits with an error. A supervised live target that exits before readiness
is also marked `failed`, even if it exits before its first startup report. The launcher selects again
against the committed ledger schema rather than exec'ing the predecessor back. Jobs' containers
are untouched. Remove `failed` to retry a given-up version only if it is a startup failure, not a
`deploy pending:` or `staged:` exclusion. Without the updated launcher, the old
in-service `WRQ_READY_SECS` rollback cannot recover a hang before the service starts. The state
directory's `startup.log` records service steps and in-process rollback reasons on a best-effort basis.

**Known-good build pins.** Pin-aware build retention honors the `good` list in the state volume's
`startup-fallback.json`; the crash-loop fallback launcher writes that list. A predecessor
that predates pin support cannot be a known-good fallback target, and a pin-aware predecessor is not
a target until enrolled. Before deploying a replacement, make sure the fallback-capable launcher
has observed the current pin-aware volume build reach readiness and stay up for five minutes. Verify
that the running volume version appears in `good` before relying on fallback; the target must also
be able to read the on-disk ledger. With existing pins or unreadable history, the image launcher
skips volume binaries that cannot honor pins and uses the image if no eligible volume build remains.
Supervised reload, apply, and manual rollback require pin support even before the first pin is
recorded: the launcher can record one while the outgoing service drains. An unsupervised live
switch requires pin support if pins exist or the history cannot be read.

**Repeated early exits.** For ordinary volume starts, three consecutive exits before
readiness within 90 seconds of each launch trigger fallback. Reaching readiness resets the count.
The launcher enrolls a pin-aware volume version after five continuous minutes ready and keeps the
last two distinct versions using the known-good build pins. Before the threshold, or if no older known-good version can start and read
the committed ledger, the launcher leaves the current version eligible and exits for the unit to
retry. It does not write a `bad` marker for an ordinary early exit. At the threshold, with an eligible
predecessor, it writes `versions/<v>/failed` for the crashing version and starts the predecessor
without restoring a backup. If the committed predecessor cannot start, the launcher reports the
failure and exits for the unit to retry rather than starting an unproven older build. If the watchdog
excludes that predecessor with its own `failed` marker, ordinary watchdog recovery resumes, including
the image service when no volume build can start. Remove `failed`
after correcting the problem. The launcher logs each
failure; the status page and `/api/config` expose the decision when a service that supports it is
answering. While no service is up, inspect the launcher logs.
Apply, live handover, and the startup watchdog still use their own guards.

<a id="deploy-the-launcher-in-the-image"></a>

**Deploy the launcher in the image.** A volume-only `just runner-deploy` or `wrq reload` does not replace
the image launcher. Build a fresh tag from a checkout with the complete watchdog (including legacy
probe) using `just runner-image <tag>`, set `WRQ_RUNNER_IMAGE` to that tag, run
`just runner-up` with the existing settings and volumes, then run its printed Quadlet reload and
restart command on pve. This is one deployment; do not roll out a watchdog without its legacy support.

<a id="restart-only-rollback-by-hand"></a>

**Restart-only rollback by hand.** Do not run `just runner-deploy` from a pre-guard checkout against
this runner: the old script can publish a boot-eligible version before the coordinator sees the
request. To return to such a build, first verify that it understands the committed ledger schema and
host config. Build it as a separate image with `just runner-image <tag>`, then manually hold the
queue and wait for `wrq queue status` to show it drained. Stop the runner unit and follow the
stop-and-select steps under **Ledger** below: move volume versions that would take precedence out
of `versions/` while retaining their files, select the older image in the Quadlet, and start the unit.
Verify the version and readiness before releasing the manual hold.

Leave the optional top-level `recovery_parallelism` key out of `host.toml` until every eligible
rollback binary understands it. Once supported throughout, set it to a positive integer to change
the bound (`1` checks jobs in series).

<a id="deploy-backup-retention"></a>

**Deploy backup retention.** The Manager must make one `backup-pre-<build>/` directory per
deploy, named for the build being deployed. Do not assume the tooling does this automatically:
`just runner-deploy` does not make this backup. Before replacing the config or switching
builds, confirm that the directory contains the pre-switch ledger and, if the deploy changes
the config, the old `host.toml`. If a required file is missing, do not proceed. Never write
separate `*.bak-*` copies.
After the switch and readiness verification succeed, keep the two newest deploy backups and
remove the older deploy backups. If the switch or verification fails, do not prune; keep the
backup needed for rollback.

The launcher's schema-raise snapshots in `backup-pre-schema-<n>/` and the `wrq update` snapshots
in `ledger-backups/` are separate retention classes. Both keep their own latest three and are
not included in deploy backup pruning.

<a id="named-forge-config-cutover"></a>

**Stopped-unit rollout for named forge config.** The Manager makes the cut. Do not use
`just runner-deploy`, `wrq reload`, or SIGHUP: the old process parses `host.toml` before switching
and refuses the new header, while the replacement refuses the old header.

1. Build the new image with `just runner-image <tag>` first so its baked fallback understands the
   new file. Keep the old image and Quadlet for rollback. Take a non-expiring manual queue hold
   and verify no `ci-` job is active, including admitted jobs still starting; use the checks in
   [Guarded runner restart](#guarded-runner-restart), not the drain notice alone.
2. Stop the unit with `systemctl --user stop wrq-runner.service`. Save the ledger and the
   mounted old `host.toml` together in the [single deploy backup](#deploy-backup-retention).
   While the unit stays stopped, prepare the new input file for `just runner-up` by replacing
   this line:

   ```toml
   [forgejo]
   ```

   with these two lines, leaving every existing setting below them unchanged:

   ```toml
   [forges.forgejo]
   kind = "forgejo"
   ```

3. Follow the [stopped-unit image selection procedure](#stopped-unit-image-selection): move
   incompatible or higher-priority volume versions out of `versions/` without deleting them. Run
   `just runner-up` with the existing settings and volumes, `WRQ_RUNNER_IMAGE` naming the new tag
   and `WRQ_RUNNER_CONFIG` naming the migrated input. This installs the new `host.toml` while the
   service is stopped. Reload systemd and start the unit as printed. Verify the version, readiness,
   and that the same hold is still in force before releasing it.

Each named Forgejo table on the combined service is polled separately. The name identifies its
jobs, even if two tables use the same `kind`. The job page shows the name when known. With several
forges configured, the job lists, Hosts and Stats also show the names, and Stats breaks down
finished CI jobs by forge. Legacy jobs without an established forge identity remain unnamed.

To roll back, retain the hold (or take it again and verify no `ci-` job is active), stop
the unit, and check that the old build can read the ledger schema.
Restore the old `host.toml` from the deploy backup and select the matching old image in the
saved Quadlet before starting. In `versions/`, leave only versions compatible with the restored
file and move any version that would take precedence over the intended old image aside. Reload
systemd, start the unit, and verify readiness and the old version before releasing the hold.
Automatic fallback cannot restore the config file.

**GitHub CI staged configuration.** Do not add a GitHub table to pve's `host.toml` or
`examples/mgr-host/` until the baked fallback build accepts it. Check all other eligible fallbacks too.
The Hosts page will report the local forge name and `github: configured, polling not built`.
Service startup does not read GitHub credentials, call GitHub or launch jobs from GitHub.
Adding a GitHub table does not change which Forgejo tables are polled or an existing job's
Forgejo freeze cap. In a [pool](pool-operator.md#github-ci-configuration-only), a GitHub-only
host is skipped when choosing the Forgejo host.

**Explicit GitHub check.** Run `wrq github check --config <local-host.toml>` from the
machine that can reach the API and read the mode-0600 `token_file`. Use `--forge <name>` to
select a table if the file has more than one GitHub forge. The command reads queued runs and
jobs for `repositories` or `organization` discovery; it does not support GitHub App credentials. It uses
the client's system TLS trust store, not the table's `ca_file`, `network` or `extra_hosts`.
A private Enterprise CA must already be trusted by that machine. The check starts no job,
registers no runner and does not require changing a deployed config.

**GitHub accept list.** Use `wrq github check --pool <pool.toml> --host <name>`
(instead of `--config`) to read the named host's config and existing `[hosts.accept]` table.
A run is eligible for launch only if its event is `push` and explicitly listed in `events`,
its branch matches an entry in `branches`, its GitHub actor login matches an entry in `actors`
(ASCII case-insensitively), and its head repository matches the run repository by ID and name
and is not a fork. The run must
have a valid attempt number; the check fails if it cannot tie queued jobs to that exact
attempt. A rerun requires both the original actor and the authenticated
rerun initiator (`triggering_actor`) to be listed. Any other configured accept-list fields also
apply. Without an accept list, every run is refused with `no accept list`. Missing required
metadata never qualifies. Fork pull requests and `pull_request_target` runs cannot qualify;
this policy accepts only pushes, even if a pull request event is listed.
Labels and room on the host cannot override the refusal.

A refused run remains in the diagnostic listing with the reason from the poll result. The
coordinator does not yet poll or launch GitHub jobs; the launch path and live views will use
this same decision when GitHub is bound to the coordinator. Repository visibility (public or
private), approval for outside collaborators and the Actions fork-workflow setting remain the
repository owner's settings; wrq does not set or enforce them.

On a workflow targeting `wrq-ci`, never use `pull_request_target`. The workflow lint also
requires `# wrq-ci-allow-pull-request: !<reviewed MR number>` on the first line for a
`pull_request` trigger. These trigger rules also apply to any job calling a reusable workflow:
the caller cannot guarantee which runners that workflow will use. That review exception to
the file check is not a launch permission.

GitHub entries are saved separately from the Forgejo map in the ledger, so a predecessor
that already supports named Forgejo tables can reopen the committed ledger. To roll back
to that predecessor, stop the affected unit, restore the saved config without GitHub tables,
and select the matching build before starting. Do not restore a ledger backup for this config-only
rollback. For a predecessor that requires `[forgejo]`, follow the full named-forge cutover rollback above.

For reference only (not a pve config):

```toml
[forges.cloud]
kind = "github"
repositories = ["example-org/example-repo"]
token_file = "/path/to/github-token"
job_label = "wrq-ci"
image = "example.invalid/actions-runner:current"
```

Use either a nonempty `repositories` list or one `organization` name. `api_url` defaults to
`https://api.github.com`; for GitHub Enterprise use its REST API base, such as
`https://github.example.invalid/api/v3`. For a GitHub App, replace `token_file` with positive
`app_id` and `installation_id` and an absolute `app_key_file` path. Never put secret contents in
TOML or in the URL. Credentials are file references only, and the files do not need to exist for
config validation.

The sizing keys are `cpu_values`, `memory_values_gib`, `default_cpus` and `default_memory_gib`
(defaults: `[1, 2, 4, 8, 16]`, `[2, 4, 8, 16, 32]`, `4` and `8`). Optional reach and storage
settings are `network`, `extra_hosts`, `ca_file` and `valid_volumes`. The defaults for `ci_cap`,
`grace` and `freeze_cap_secs` are `"3h"`, `"2m"` and `120`. Other keys, including Forgejo's
registration and job image keys, are refused for `github`. The named runner image is protected
from image cleanup if present. It does not need to exist locally for startup or version-image
recording.

**Staged rollout for load-aware admission.** Deploy with `host.toml` unchanged and
`[admit_by_load]` disabled. All existing keys still parse; `overbook_cap` is ignored and logged as
deprecated at startup and reload. After the runner is ready, the owner or Manager can enable
admission by changing only `enabled = true`; the new settings have defaults.

<a id="fallback-compatible-host-config"></a>

Older binaries reject new keys before opening SQLite. Add a new key only after every eligible
fallback understands it: the live-switch predecessor, the older volume versions the launcher may
try at startup, and the runner image binary. Before adding keys, save the shared-format file as
`host.toml.pre-load`. To recover to an older build that cannot parse the new keys, restore that
file as `host.toml` before switching or restarting; automatic fallback does not restore it.

<a id="stopped-unit-image-selection"></a>

**Ledger.** To deploy a schema raise without a live reload, build the intended checkout with
`just runner-image <tag>`. Check the new image's schema with
`docker --context <context> run --rm --entrypoint /usr/local/bin/wrq localhost/wrq-runner:<tag> version --check`
using the same Docker context as the build. Stop the runner unit,
and move any volume executable that would take precedence out of `versions/` while preserving its
files for rollback. Run `WRQ_RUNNER_IMAGE=localhost/wrq-runner:<tag> just runner-up` with the existing settings and
volumes, then run the printed Quadlet reload and restart command. The intended executable now
starts from the image under its own launcher. Verify it with `wrq version --runner`. Do not use
`just runner-deploy` for this procedure: it requests a live reload. A candidate staged by the
update API is also not boot-eligible while its staged marker is present.

For a schema raise selected at startup, the launcher requires a candidate advertising both
`handover` and `working_ledger` in `version --check`. It checks space for two SQLite copies:
a consistent, standalone snapshot at `backup-pre-schema-<n>/state.sqlite` (including committed
WAL), and a separate working ledger. The candidate migrates and reconciles on the working
ledger without accepting HTTP or coordinator socket requests. It closes the working ledger,
then waits for the launcher to publish it. Requests can be served only after the candidate
reopens `state.sqlite` and reports readiness. Schema-neutral starts still answer during recovery
and do not take a pre-schema backup.

The launcher logs the backup, publication or discard paths and keeps the latest three managed
backups. Before the rename, a failure leaves the original data in place; after rename, the new
schema is authoritative and older versions cannot read it. A stop interrupts copying without
starting the candidate. A later backup attempt reclaims marked staging directories left by an
interruption. When the launcher refuses a volume candidate, it writes a `failed` marker before
trying a compatible fallback. Correct the problem and clear the marker with the runner stopped,
then retry by unit restart, not live reload. If writing the marker fails, the launcher tries only the
image, with live version switches disabled until restart. If no eligible executable can start,
startup fails closed.

For a live reload, an older image or any other path that bypasses isolated startup, take a
stopped-runner backup of `state.sqlite` and any `-wal` and `-shm` files before allowing a schema
raise. An uncooperative candidate must not be used for an automatic schema raise; use a
cooperative build or perform the migration with the runner stopped and a verified backup.
Always stop the runner and all ledger access before replacing ledger files by hand. A SQLite
lock does not prevent a filesystem rename.

**Recovering a failed schema raise by hand.** A candidate that migrated the shared ledger may
leave it unreadable by older versions. The launcher's `versions/<v>/failed` marker for a given-up
schema-raising volume candidate identifies its backup and says it was not restored. Before restoring,
stop the runner and all other access to the database. Preserve the current `state.sqlite` and any
`state.sqlite-wal` and `state.sqlite-shm` together for inspection. Check whether restoring would
discard writes made after the backup. If you decide to restore, move that whole current set out of
its original paths and copy the named backup's `state.sqlite` into place; never pair a restored
file with the old sidecars. Leave `failed` in place to start the older version. If the failed
executable was the image, find its backup path in the unit log; there is no volume marker for it.
Before restarting, compare the restored schema with every eligible volume manifest and the image's
`version --check` output. Move any other schema-raising volume versions out of `versions/` and,
if necessary, reinstall the previous image so the image fallback will not raise the schema either.
Remove `failed` only if you intend to retry the failed version. The Jobs' containers can remain
running throughout.

**Retention.** After reconciliation and `WRQ_READY_SECS` (default 120 seconds), measured from service
start, the runner keeps the newest three versions, the running version and the newest version whose
manifest protocol can serve the image launcher's protocol and has no bad marker or ledger-schema skip.
Other versions are removed (`wrq: pruned version <v>`); a removal error is logged and does not prevent
other removals or service. An internal apply pins its predecessor; an ordinary reload does not. If the launcher
protocol is unknown (an older launcher or a direct run), nothing is pruned, and `wrq version --runner
--all` says `pruning skipped: launcher protocol unknown`.

**Deploying.** `just runner-deploy` builds committed `HEAD` on the Docker host while jobs run; local edits
are not included. Before publishing the version it prints the running and candidate `ledger_schema` and
the host's one-minute load average. A schema increase above the top-level host config setting
`deploy_max_load` (default 20) is refused; a schema-neutral deploy is not refused for high load. This
check does not take a backup or hold the queue. Before running the recipe, take the predecessor's
reading for the [coordinator CPU comparison](#verify-coordinator-cpu-after-a-deploy).

Before publishing, deploy also checks for running or stopping Forgejo one-jobs with `wrq vm ls-active`,
which excludes ledger history. The request deadline defaults to 5 seconds; set
`WRQ_DEPLOY_JOBS_TIMEOUT_SECS` or `--jobs-timeout-secs SECONDS` (positive whole seconds) to override it.
An unavailable list refuses the deploy unless forced; there is no full ledger fallback.

After building, deploy holds the queue while running or stopping jobs finish. `just runner-deploy --hold-limit MINUTES` overrides
`WRQ_DEPLOY_HOLD_LIMIT_MINUTES` (default **30**, `0` unlimited); there is no `host.toml` key. `wrq queue status` shows the reason, age, limit and time left.
At expiry, the coordinator releases admission without stopping any job. Deploy does not switch; both the deploy log and queue status say why. Retry, allow more time or use `--force`.

```mermaid
flowchart TD
  Hold[Hold admission and wait for running Jobs] --> Drain{Drained before expiry?}
  Drain -- No --> Expire[Release admission; leave running Jobs alone]
  Drain -- Yes --> Publish[Publish candidate with startup and reload exclusion]:::new
  Publish --> Check{Same hold still active and queue still drained?}:::changed
  Publish -- Client disappears before request --> Abort[No switch; candidate stays excluded]:::new
  Check -- No --> Abort
  Check -- Yes --> Probe[Validate the named version and config]:::changed
  Probe -- Refused --> Abort
  Probe --> Deadline{Hold still within its limit?}:::new
  Deadline -- No --> Abort
  Deadline -- Yes --> Exec[Plan the switch; clear the exclusion at exec]:::new
  classDef new fill:#d4f4dd,stroke:#2a9d4a,color:
  classDef changed fill:#fff3c4,stroke:#d4a017,color:
```

An interrupted or expired deploy may leave the candidate in `versions/` with a `failed` marker
beginning `deploy pending:`. Startup and ordinary reload skip it even if no client cleanup runs.
Do not remove the marker to retry: run a fresh deploy instead.

**Bootstrap guarded publication.** A normal deploy checks the running service's full commit against
the checkout's Git history before holding the queue, and again after the drain before placing a
candidate in case the runner fell back while waiting. If the deploy says
the runner predates guarded publication, use a disposable worktree at the desired new commit and
restore `just/scripts/runner.sh` and `just/scripts/runner-deploy.sh` there from the running commit
named in the refusal (`git restore --source=<running-commit> --worktree -- <paths>`). Run
`just runner-deploy` there once: the matching scripts drive the switch, but the image is built from
the worktree's `HEAD`, so it contains the new binary. Resume deployments from the unmodified
checkout after the switch. If the running commit or its ancestry is missing, fetch the history
before retrying. For a legacy predecessor without cooperative handover, use the restart-only
procedure below instead.

Deploy does not take over manual holds. `--force` skips the hold and drain, risking active Forgejo one-jobs when their filtering socket closes.
To upgrade a cooperative runner without deploy holds, manually hold and drain, then use `--force` and release the manual hold after the switch. Other switch paths do not use this guard.

#### Restart-only from a legacy predecessor

Live deploy requires both the running service and the
image launcher to advertise cooperative handover. If either cannot, follow **Deploy the launcher in
the image** above and use the [guarded restart](#guarded-runner-restart). If the legacy service
cannot confirm the manual hold and active-job list, stop the procedure. Do not substitute a direct
restart or a live `wrq reload`. The page and API are briefly unavailable; running jobs' containers keep
running. `just runner-deploy --force` overrides the deploy pre-checks, not the runner's compatibility
checks or the requirement for a service that understands target-bound reload. It is not a substitute
for installing a cooperative launcher. Leave `deploy_max_load` unset until all eligible fallback
binaries can parse it.

A live deploy places the binary, UI and manifest under `versions/<crate version>-<unix time>-g<full sha>/`
and sends one reload naming the checked version to that same container. If the runner would select
a different version (including a newer one left in the volume), it refuses before scheduling a switch.
Before publishing anything, the deploy verifies that the running service understands target-bound
reload. If that check fails, even `--force` cannot publish the candidate, and there is no unqualified retry. It requires a `wrq` client (`WRQ_BIN`, `tmp/wrq` or `wrq`
on `PATH`), jq and Python 3.11 or newer. It observes the runner, not just the reload reply, for up to
`WRQ_RECONNECT_SECS` (default 600 s, plus any final probes), and ends with one verdict:

- `now running <v>`: the placed version reports `service up` and is not Recovering. Only this exits 0.
  Run `wrq self-update` on each Linux host that carries a client. Include the
  [coordinator CPU comparison](#verify-coordinator-cpu-after-a-deploy) in the deploy report.
- `given up: <reason>; running <old>`: startup failed, reload was refused, progress stalled, or the
  deploy ran out of time without readiness or verified progress. If no service answers, the running version
  is reported as unconfirmed. A deploy observation deadline does not itself stop an in-flight switch.
- `still starting: step <x> <n>/<m>, progressing`: the deploy observation window ended with recent
  movement observed from the live candidate, using the launcher's stall window. The count is omitted when the step has none, and `?` means the total is not
  available yet. Watch `wrq version --runner` and the runner log; do not retry while it is progressing.

A version explicitly refused by the runner is removed only if an older version still answers after
60 seconds. Before removal, the deploy renames the directory outside `versions/`, checks runner
processes and the reported version, and restores it if it may be in use. An exec already in flight can
still race the scan; there is no shared lock with the runner. For other failures, check the runner log
and `versions/<v>/failed` or `bad` before retrying. If the predecessor or image launcher is legacy,
retry using the **restart-only** rule above, not `wrq reload`. The build's temporary image tag is removed
at the end of live deploy; no running container is stopped.

#### Verify coordinator CPU after a deploy

In every deploy report, `wrq-mgr` records the coordinator process CPU **before → after** the
version switch. Take the baseline while the predecessor is still serving, and keep its
build and reading with the deploy record. After the target reports `service up` and is no longer
Recovering, take the same reading for the new build when the ten completed UTC minutes all
started after readiness. Do not extend a deploy hold for this reading. If readiness was not confirmed, report
the after reading as unavailable, not as a reading for the target.

For each reading, take the full version from `wrq version --runner --long` (the `runner` line,
without `runner` or the protocol). On the coordinator's Podman host, as the user who owns its
state volume, set `build` to that version and run the read-only query below. `wrq-state` is the
default volume name; substitute the deployed name if different.

```bash
build='<full running version>'
volume_path=$(podman volume inspect --format '{{.Mountpoint}}' wrq-state) &&
python3 - "$volume_path/samples.sqlite" "$build" <<'PY'
from pathlib import Path
import sqlite3
import sys
import time

samples, build = sys.argv[1:]
now = time.time_ns // 1_000_000
end = now // 60_000 * 60_000
try:
    with sqlite3.connect(Path(samples).resolve.as_uri + '?mode=ro', uri=True, timeout=2) as db:
        percent, minutes, newest = db.execute('''
            SELECT AVG(process_cpu_ms) / 600.0, COUNT(*), MAX(ts_ms)
            FROM runner_usage
            WHERE ts_ms >= ? AND ts_ms < ? AND build = ?
        ''', (end - 600_000, end, build)).fetchone
except sqlite3.Error as error:
    print(f'{build}: unavailable ({error})')
else:
    if minutes == 0:
        print(f'{build}: unavailable (no runner usage minutes in the last 10 completed minutes)')
    else:
        age = (now - newest - 60_000) // 1_000
        threshold = 'below 25%' if percent < 25 else 'at or above 25%'
        print(f'{build}: {percent:.1f}% of one CPU '
              f'({minutes}/10 minutes, newest ended {age}s ago); {threshold}')
PY
```

`ts_ms` is the start of the runner usage minute. The query covers exactly the ten completed
UTC minute buckets and averages only the stored rows for the named build: 600 ms of process CPU
per minute is 1% of one CPU. Age is measured from the end of the newest matching minute. Missing
minutes are not zero CPU; report partial coverage or an unavailable reading (including a
predecessor without the table) rather than calling it a complete comparison.

Include both readings with build names, coverage, age, threshold status and whether the queue was
quiet in each window. Compare like with like: if coverage is incomplete or queue activity differs,
say so rather than concluding that the switch changed CPU. The owner's goal on a quiet queue is
**below 25% of one CPU**. Use the threshold status, computed before rounding, to flag a quiet after
reading marked `at or above 25%`. Also flag a rise on comparable windows. This is deploy
verification evidence, not a switch or rollback condition.

#### Runner version candidates

The `runner-version` container job declares 2 CPUs, 4 GiB and priority 0. It uses the generic job
image and the shared Cargo and sccache volumes. The version name is `<crate-version>-<unix-time>-g<full-commit>`; the crate version and time keep the switch's
numeric ordering, and the manifest must name the directory exactly. The candidate helper collects
complete output in `candidate-<job-id>/` beside `versions/` and records its checksum, ledger schema,
and job ID (for the log) in `state.sqlite`; a failed build gets a reason but no complete candidate.
The completion helper moves the whole candidate into `versions/<version>/` with a `failed`
marker reading `staged: not yet applied`. Both startup and reload skip it, and its history
says `never applied`; publication does not switch the runner. The store keeps one active
request and one pending replacement across restarts. Trusted local submission caps the job's
CPUs and memory at `[build]` and runs without a timer. History keeps 200 rows without deleting
version files.

The fetch runs in the coordinator's runner container, using that container's DNS, network and
trusted CAs. It verifies the commit on the requested branch and gives the build container only
a source archive, without `.git`. The four job arguments remain the credential-free HTTPS URL,
branch, full commit and expected version. The Forgejo one-job's reach settings are not injected.

**Provision the runner version fetch credential.** The operator creates a dedicated HTTPS Git
read-only token restricted to the single repository in `[update].repository`. Do not reuse the API
check token (`[update].token_file`). Store one line, `username:token`, in a private Podman secret
such as `wrq-version-git`; do not put its contents in host config, the state volume, a command line
or a log. Name the runner-local path in that host's `[update]` table:

```toml
fetch_token_file = "/run/secrets/wrq-version-git"
```

Include `wrq-version-git` in `WRQ_RUNNER_SECRETS` (keeping the existing names) when running
`just runner-up`. Restart the resulting unit to apply the new read-only secret mount; a live
version switch does not change mounts. Put the private CA in the runner container's trust store
and use the final HTTPS clone URL (fetch does not follow redirects). The isolated fetch alone
receives the credential. An unset, missing or empty file fails version builds without affecting
branch checks. Do not mount the secret into any build container. Before enabling the new key,
ensure eligible rollback versions understand it; remove the key before starting an older binary.

#### Runner update API

On the combined service, `GET /api/v1/client/update` returns the running
version, last check, hold, builds in flight and up to ten recent records. Use
`GET /api/v1/client/update/progress?version=<version>` to read progress for a specific request.
`POST /api/v1/client/update` takes JSON with `verb`: `check`, `build`, `hold`, `unhold`, `apply`
or `rollback`. Hold survives restarts and skips scheduled checks, not explicit requests. Unhold
lets the timer check again at its next interval. Apply takes an optional `version` (default: newest
staged version) and `confirm_schema: true` for a schema change. Rollback selects the version the
running version replaced, not the next newest installed version, and refuses across a migrated ledger.

Apply requires a complete running version under `versions/`. If the
runner is only in the image, bootstrap a cooperative image with `just runner-deploy`; for a legacy
image, first follow the [restart-only rollout](#restart-only-from-a-legacy-predecessor). Preparation requires
explicit confirmation for a schema-changing version. Both commands take a consistent SQLite backup
before scheduling the switch at a quiet point; retry if an image build, prune apply or admission is in flight. The three newest backups are under `ledger-backups/` in `wrq-state`, in directories
named for the time and previous version. They contain `state.sqlite`, not Job outputs or metrics.
The apply switch writes an intent before exec and records the health outcome in `wrq update status`.
A successful command reply means scheduled, not healthy. After either kind of rollback, check
`wrq version --runner` for the predecessor, `wrq update status` and the replaced version's `failed`
marker for the reason, and `wrq status --all` for the admitted Jobs. Manual rollback requires an
updated launcher: if refused for missing launcher support, restart the unit under the updated image
before retrying. Only after the predecessor reports ready does the launcher exclude the replaced
version and record the operator-requested rollback. A failed predecessor startup leaves the source
eligible and records the failure in update status. If the ledger is busy at readiness, the launcher
retries recording the outcome while the predecessor serves; no unit restart is needed. `[update].health_secs`
sets the deadline (default 120 seconds); leave it unset while an older binary that does not recognize
this key is eligible for rollback.

If the deadline expires during ledger startup, wrq saves the failure outside SQLite and exits
without execing the predecessor. A coordinator that understands the intent checks the committed
schema on restart. The updated launcher settles a failed apply before starting a predecessor
that cannot read the intent. If migration committed, older versions cannot start. A live apply
uses the pre-switch copy under `ledger-backups/`; it does not use the launcher's schema-raising
startup snapshot in `backup-pre-schema-<n>`. To recover from a failed live apply after migration,
stop the runner, restore the matching pre-switch ledger backup, and clear the failed marker only
when ready to retry that version. Never restore over a running coordinator.

`build` checks the configured branch and queues a newer green head. To accept other gate evidence,
set `allow_unverified: true`. To bootstrap a runner whose commit is unknown, also supply `commit`
as a full lowercase SHA from the configured branch. The override does not bypass candidate version
lookup: the build is refused if the Forge cannot provide its workspace package version. The build
reply names the build identity, not a staged artifact. A same-identity retry can return a prior
terminal result; poll `/progress` for that identity. `passed` refers to the Job; only `staged`
confirms publication. The most recent 200 displaced pending builds report `superseded`, including
after restart; an unrecognized identity reports `unknown`. These endpoints add no permission check.

The runner update CLI requires an HTTP URL (`wrq config set url`).
`wrq update check`, `status`, `hold`, `unhold`, `build [--commit <sha>] [--allow-unverified]`,
`apply [<version>] [--confirm-schema]` and `rollback` each make one request. Use `--allow-unverified` with an
explicit commit or to build without green gate evidence.

`wrq update` requests a build and prints progress to stderr. A passed build Job is not yet
published: the command waits for the version to be staged before requesting apply for that
version. `wrq update --build-only` stops successfully at staging. A failed or superseded build
exits nonzero without applying. To apply a schema-changing build, use `--build-only` first, then
`wrq update apply <version> --confirm-schema`. Progress reads reconnect after temporary outages (`WRQ_CALL_SECS`,
`WRQ_RECONNECT_SECS`); build and apply requests are not replayed. Interrupting the wait does not
cancel the build.

**Which version runs.** `wrq version --runner` asks the runner (`runner 0.1.0-1763500000 (protocol 5)`, and on stderr
`recovering` until it has reconciled its jobs); `GET /api/status` has the same `version`, and the page shows it under
its name (`v0.1.0-…`). A runner using the image's own executable reports `<crate version>-g<full sha>`
for new images, or just the crate version for legacy images. `wrq version` alone prints the client's build. Use `wrq version --runner --long` for the full name required by volume paths, manifests and update targets; the short label (for example `0.1.0-g4855e72`) is for display only. `docker exec … wrq vm` runs the image's binary, which only relays.

**What the runner uses.** `wrq status --runner` prints the runner process's own memory and CPU
(`runner uses 52.3 MiB and 1.2% CPU averaged over 3h 12m`): resident memory now, and the CPU time of the
process and of the `docker` calls it has waited for, averaged since the service started counting. The Hosts page
ends with the same line, from `GET /api/status` (`usage`). They need no Arcane. An idle runner with a long ledger is
meant to stay under 100 MiB and 3 percent CPU. The Linux-only `runner_use_tests` use fake Docker: the e2e set
(`just e2e`) measures 1,337 ended and 3 running jobs for 15 s at rest, under 100 MiB resident and under 25 percent
CPU in a debug build (3 percent is asserted only in an optimised build). The gate checks 100 answers of the job list
for 2,000 ended jobs without 20 MiB of peak growth. Neither says anything of an hour.

On Linux, `top -H -p <pid>` shows named roles such as `tick` for the service loop, `http-worker`
for request handling, `http-io` for the connection pool, `sampler` for container usage, and
`poller-<forge>` for forge polling. The forge suffix is shortened to fit the 15-byte kernel name.

`wrq status --runner` also shows HTTP route costs since process start, sorted by total handler CPU.
Each row groups a route template and response status class (such as `4xx`), not a URL, job ID,
query or client. Counters are read without stopping concurrent requests, so figures can reflect
different instants. The CPU
clock counts only the handling thread up to response preparation, not time waiting or CPU on
other threads. The p50 and p99 are upper bounds from wall-time buckets over the same span. Bytes
are body bytes prepared, or streamed bytes counted when a stream closes, not confirmed delivery.
Use `wrq status --runner --json` for the optional `http_route_costs` field.

On Linux, `wrq status --runner` also shows a thread CPU report: CPU seconds since process start
and for approximately the last minute, grouped by kernel thread name (e.g. `tick` or `sampler`).
The minute needs at least 60 seconds of readings. The independent `process total` includes the CPU
of threads that exit between samples; those threads' unobserved CPU cannot be attributed to names.
Neither figure includes child processes. Linux can truncate thread names to 15 bytes.

The same command shows the latest stored **runner usage minute**, including its age, gauges,
thread groups and route costs. The `exited` row is process CPU that could not be assigned to a
thread group. The **wrq itself** section of Stats shows the last hour and day independently of job
filters, with sampled minutes, the `exited` share, and the five endpoints with most handler CPU.

**What bounds the runner's memory.** The runner grew by about 200 MB an hour because its maintenance pass (every three
minutes, and at the start) read every attempt directory of the host, log included, into one list, and the memory of all of
them was held at once (1,427 attempts of 569 MB peaked at 2.1 GiB). A pass now polls and reads one attempt at a time and keeps only
what the sweep and the retention decide by. The ledger keeps the newest 500 ended container jobs
(`ENDED_KEPT`) plus older records still needed to confirm local attempt expiry. It drops eligible
older records at startup or at the next save. The job list, `wrq ls --all`, History, and Stats
(including its totals) reflect the records that remain, so they can include more than 500 ended
container jobs. Ended TLA and Quint jobs stay because their content ids and results serve the cache. The run history of model checks (`record_run`, in the store) is separate and keeps the older runs under its own
retention. Logs and outputs are kept or expired by the host's retention as before. The job list never opens an ended job's attempt file:
its lines are counted when it ends (and once at the first start that finds it without), and a submission's archive is read as a stream,
not held expanded in memory. The runner image sets `MALLOC_ARENA_MAX=2`: every page request is a thread, and with the default of
eight arenas a core the freed copies of the ledger stayed held (111 MiB against 207 to 344 MiB at 1,400 ended jobs).
The Linux-only `e2e_memory_tests` scenario checks this under `just e2e`: with a test cap of 50 ended jobs,
the peak memory with the page open and maintenance running after 200 ended jobs is within 12 MiB of that after 100.
This service-level band is not checked in the gate.

**The client of a machine.** `wrq self-update` replaces the running client with the one the runner runs (`GET
/download/wrq` of `WRQ_URL`, default `https://wrq.pve.local`; when that fails, `docker --context <context> exec <runner> cat
/proc/1/exe`, held to the sha256 the runner's `version` verb reports). The download must match the runner's sha256 and run
(`wrq version`), else nothing changes; it is moved in atomically and the previous client stays as `wrq.old`; the old and new
`wrq version` lines are printed. `wrq install [--to <dir>]` does the same into `<dir>/wrq`, default `/usr/local/bin` if
writable, else `~/.local/bin`; `wrq self-update --to <dir>` replaces `<dir>/wrq`. `wrq version --runner` says on stderr when the
client is not the runner's build and to run `wrq self-update`. The runner serves a Linux x86-64 binary, so on any other
machine (the Mac) `self-update` and `install` stop at once, naming the platform, and `version --runner` adds no note.

*The Orca host.* The Workers run in Orca's container on pve. Install the client once where their `PATH` finds it, with the
CA trusted as for the other pve tools:

```sh
curl -fsSL https://wrq.pve.local/download/wrq -o /usr/local/bin/wrq && chmod +x /usr/local/bin/wrq && wrq config set context pve
# or, with no HTTP route: docker --context pve exec wrq-runner cat /proc/1/exe > /usr/local/bin/wrq && chmod +x /usr/local/bin/wrq
```

After that `wrq self-update` keeps it current, and a Worktree needs nothing: `just ci` uses `WRQ_BIN`, else this `wrq` on `PATH`, else
`tmp/wrq`, and builds only when none exists. After a `just runner-deploy` the first gate of a Worker stops with exit 64 ("speaks
another protocol") until `wrq self-update` has run on the host; with `WRQ_CI_SELF_UPDATE=1` in the Workers' environment that gate runs
it itself, says so in its log and goes on. The directory of the installed client must be writable by whoever runs `self-update`.

**Rolling back by hand.** Follow the [drained restart procedure](#restart-only-rollback-by-hand)
above. An older target can support cooperative handover and still predate guarded publication.
The rollback image must be able to read the committed ledger schema.

### How the runner comes back after a host restart

The runner is a [Quadlet](https://docs.podman.io/en/latest/markdown/podman-systemd.unit.5.html)
unit, as `traefik` and `forgejo` are on pve.
Their containers come back after a reboot because they carry `PODMAN_SYSTEMD_UNIT=<name>.service`:
the account's user systemd generates a service from each `.container` file in
`~/.config/containers/systemd/` and starts it at boot (lingering, above, keeps the account's
systemd running without a login). `tlcq-runner` is a Compose project and is not started by Quadlet. A container
started with `docker run --restart unless-stopped` has no unit, and Podman honours that policy
after a reboot only when `podman-restart.service` is enabled; nothing set that up, so on 2026-11-18
`wrq-runner` stayed `Exited (0)` after pve restarted until someone started it by hand.

`just runner-up` writes `wrq-runner.container` (named after `WRQ_RUNNER_CONTAINER`) with the image,
volumes, labels, environment, `Restart=always`, `StopTimeout` and `WantedBy=default.target`. It finds the directory
from the Podman account's storage root (`/srv/podman` on pve: `/srv/podman/.config/containers/systemd`;
`WRQ_RUNNER_UNIT_DIR` overrides it) and writes the file through a short-lived container that mounts it,
because the Docker API cannot run `systemctl`. On pve, as the Podman account, reload the user units
with `systemctl --user daemon-reload`. For a running unit use [the guarded restart](#guarded-runner-restart).
On first install, when there is no running unit to protect, use `systemctl --user start wrq-runner.service`.

The Quadlet creates the host engine log directory at startup and binds it at `/run/wrq-job-logs`
inside the runner. `[logs] dir` defaults to `/dev/shm/wrq` when omitted. **Do not add a `[logs]`
table to pve's host files or `examples/mgr-host/host.toml` until the baked fallback build accepts it.**
For a later custom path, choose an absolute directory on host tmpfs. Drain and clean up old attempts
before changing the mount; `runner-up` refuses a different path while the old config volume exists.
Refresh the Quadlet and restart the runner; deploying only a binary cannot install a mount.
Standalone pool runners need the same bind and `WRQ_JOB_LOG_HOST_DIR` set to its source if custom.
Without the mount, the runner retains the `json-file` fallback.

Admission holds 64 MiB of `[memory] reserve` per Compose service, including the incoming job, until
attempt cleanup. This is a ceiling per current engine log file, not measured use or a change to a
job's memory limit. The same conservative charge applies on a runner that falls back to `json-file`.
Allow headroom in the reserve for the host, runner and short-lived old generations during rollover.
The job view reports the sizes of the remaining engine files at teardown, not the bytes previously
discarded by rotation.

To override the pool coordinator's HTTP log cache age, create a Quadlet drop-in on pve as the
Podman account (replace `wrq-runner` if `WRQ_RUNNER_CONTAINER` names another unit). For example,
this sets one day:

```sh
mkdir -p ~/.config/containers/systemd/wrq-runner.container.d
printf '[Container]\nEnvironment=WRQ_HTTP_LOG_CACHE_MAX_AGE_SECS=86400\n' > ~/.config/containers/systemd/wrq-runner.container.d/10-log-cache.conf
systemctl --user daemon-reload && WRQ_RUNNER_CONTAINER=wrq-runner just runner-restart
```

Quadlet reads the drop-in when generating the service; it supplies the variable to the container,
not just to systemd. `just runner-up` rewrites the `.container` file but leaves its `.container.d`
directory intact. To restore the default, remove the drop-in and repeat the reload and guarded restart.
If `WRQ_RUNNER_UNIT_DIR` selects another Quadlet directory, place the drop-in beside that unit instead.

When the page is published (`WRQ_RUNNER_HOST_NAME`), the unit joins the network `WRQ_RUNNER_NETWORK`
(default `exposed`). That network is a Quadlet network on pve (`exposed.network`), created at boot by
`exposed-network.service`, so the unit has `Wants=` and `After=` that service (`<network>-network.service`);
without the ordering a cold boot could start the container before its network exists. The unit also has
`RestartSec=5` and `StartLimitIntervalSec=0`, so a start that fails once is retried until it works and systemd
never leaves it `failed` after the default five tries in ten seconds. This ordering is reasoned from how the other
tenants' units work, not observed on a reboot of pve.

To move the runner from a container started by hand (the state): `just runner-down`
(the volumes stay), `just runner-up`, then the first-install reload and start commands above.
`runner-up` refuses while a container of that name that no unit started exists. After the move, `just runner-down` refuses too, because
`Restart=always` would start a container stopped through Docker again: stop it with
`systemctl --user stop wrq-runner.service`.

Verify it, from the Mac, with the check that needs no shell on pve:

```sh
just runner-status # exit 0 and "would start after a host restart: yes", or NO with the reason
```

It says yes when the unit file is in the directory with `Restart=always` and `WantedBy=default.target`
and the running container carries the label `PODMAN_SYSTEMD_UNIT=wrq-runner.service` (systemd loaded
the unit and started it); a hand-started container, a missing file or a missing container each say NO.
It cannot see lingering; the other Quadlet tenants coming back after a reboot is the proof of it. The
final proof is a reboot: `docker --context pve ps` shows `wrq-runner` up with the other tenants, and
`wrq status` answers.

### Where the usage numbers come from

The job page's CPU and memory (the graphs, the live numbers, the peak memory) and the memory-quota watch are
read once a second from the job containers' cgroup files, with no child process (`docker stats` was one per
sample,). The runner sees only its own cgroup, so the unit
mounts the host's cgroup tree read-only and names it:

```
Volume=/sys/fs/cgroup:/host-cgroup:ro
Environment=WRQ_CGROUP_ROOT=/host-cgroup
```

For each container id Docker lists, the runner finds `docker-<id>.scope` or `libpod-<id>.scope` under that tree
(on rootless Podman: `user.slice/user-<uid>.slice/user@<uid>.service/…/libpod-<id>.scope`) and reads
`memory.current` less `inactive_file` of `memory.stat` for displayed usage (what `docker stats` calls
usage), the separate quota-watch fields described above, and the growth of `usage_usec` in `cpu.stat` over the time since the last reading (thousandths of one CPU). A container's first
reading has no CPU. A container whose group is not found is
no reading and the last usage stays; without the mount (a unit written before this, or a host without cgroup v2)
the page shows no usage. After `just runner-up` writes the unit again, run `systemctl --user daemon-reload`
and [the guarded restart](#guarded-runner-restart). A running job's page shows its CPU after two samples.
If rootless Podman refuses the mount, or the groups are not readable by the runner's account, the
sampler is to read Docker's container-stats call over the socket the runner already has, with a client timeout.

On the job page, **Resources** shows written bytes by container name for the current or last
attempt. The runner sums observed
`wbytes` counters from cgroup v2 `io.stat` across devices and keeps them after the containers
exit. Saved counters survive a runner restart. A replacement that reuses a name in the same
attempt adds its writes to that row. The same container name labels its memory chart
when available. Use the database container's row to compare runs with and without a tmpfs mount.
Sampling needs readable `memory.current` but does not require a complete memory split. Writes
after the last readable sample may be missed; a missing row (including on older jobs) is not zero.
The job-wide total still uses the current runner's observed counters, so after a restart it can
be smaller than the saved breakdown.

### The checker images and jars

TLA and Quint jobs run in two images that must already be on the runner's Docker host, because
their Compose projects never pull (`pull_policy: never`); a missing image fails the job at its
start. Their tags are the pin files in the checkout the runner is built from:

| Image | Tag file | Built by |
| --- | --- | --- |
| `localhost/wrq-tla:<tag>` (Java, tlx, the two jars) | `docker.compose/tla-image-tag` | `just tla-image` |
| `localhost/wrq-quint:<tag>` (Node, patched upstream Quint, Apalache) | `docker.compose/quint-image-tag` | `just quint-image`, after the TLA image |

Check them before a deploy, and build only the one that is missing (an existing tag is refused;
change the tag file when an image's sources or pins change):

```sh
docker --context pve images --format '{{.Repository}}:{{.Tag}}' | grep -E 'wrq-(tla|quint)'
echo "wrq-tla:$(cat docker.compose/tla-image-tag) wrq-quint:$(cat docker.compose/quint-image-tag)"
```

`just tla-image` takes `tla2tools.jar` and `CommunityModules-deps.jar` from its argument,
`WRQ_JARS` or `~/.local/share/wrq/jars`, and checks each against `docker.compose/jars.sha256`
before the build; the image keeps them in `/opt/wrq/jars`. On a machine without them, copy them
out of the image on pve (the commands are in [TLA.md](../docker.compose/TLA.md)). On 2026-11-17
pve had `wrq-tla:29` and `wrq-quint:9`, which are the tags on `main`, and
`wrq-ci:1.99.1-3-amd64`; the acceptance of
 used exactly those.

### Cut over the Quint pin and image

The Manager owns this cutover. The new runner uses `localhost/wrq-quint:12` and rejects the
old Quint identity; a queued job or a kept checkpoint is not migrated by switching versions.

1. Block old-pin Quint submissions at their sources, including automated submitters, and
   confirm any in-flight submissions have completed or been aborted with no retries pending.
   A queue hold does not block submissions. Keep the submission block in place through the
   switch. With the old runner and `wrq-quint:9` still in service, let old-pin Quint jobs finish.
   Resume paused or at-cap jobs on the old runner and let them finish there, too.
2. Hold admission with `wrq queue hold --reason 'Quint pin cutover'`. Set `WRQ_URL` to the
   coordinator's HTTP base URL. Use one unscoped status response for all worktrees and pool
   hosts. The response includes counts before clipping and full records for the jobs it
   returns. Compare the nonterminal count to those records: ended history may be omitted,
   but no nonterminal record may be missing. Do not paginate `wrq ls`: a job ending between
   requests can move the cursor past a paused job.

   ```bash
   (
     set -euo pipefail
     snapshot=$(curl --fail --silent --show-error --max-time 30 \
       "${WRQ_URL:?set the coordinator URL}/api/v1/client/status")
     jq -e --arg mode "${INVENTORY_MODE:-quint}" '
       if $mode != "quint" and $mode != "all" then
         error("INVENTORY_MODE must be quint or all")
       elif.queue_hold == null or.recovering != null then
         error("coordinator must be holding admission and not recovering")
       elif (.job_counts | type) != "object" or (.jobs | type) != "array" then
         error("missing status inventory or phase counts")
       else
         [.jobs[] | select(.phase != "Ended") ] as $live
         | if ($live | length) != ([.job_counts | del(.ended) |.[]] | add // 0) then
             error("incomplete nonterminal job inventory")
           else
             [ $live[] | select($mode == "all" or ((.tla.identity // "") | contains("; quint ")))
               | {id, name, phase, host, identity:.tla.identity} ]
             | if length == 0 then true else error("nonterminal jobs: " + tojson) end
           end
       end' <<< "$snapshot"
   )
   ```

   Proceed only if the check succeeds and prints `true`. Otherwise defer deployment. If
   old-pin jobs still need admission to finish, release the hold on the old runner with
   submissions still blocked, then repeat the check under a fresh hold.
3. Before switching versions, block **all ordinary submissions** independently of the queue
   hold, including automated submitters and Forgejo polling. Let in-flight submissions settle.
   For the smoke-only window, require a complete inventory with **zero nonterminal jobs of
   any kind**, not just zero Quint jobs. Rerun the snapshot check above with
   `INVENTORY_MODE=all` exported. If any remain, defer the switch. If work needs admission to finish, drain it on the old
   runner with ordinary submissions still blocked, then re-hold and check again.
4. With the queue held, put `localhost/wrq-quint:12` on every eligible host and deploy the
   new runner version. Once it is ready, verify the hold and empty inventory again with
   `INVENTORY_MODE=all`. Keep ordinary submissions blocked and use an updated client to submit
   only the smoke jobs: the holder with `now <= 6` on tlx and TLC and the tlx
   named witness with `must_fail = "NeverAtTheEnd"`. Run `wrq queue release` to admit those jobs;
   the global hold cannot admit even smoke jobs. Record their IDs and require fresh attempts,
   not cached verdicts.
   Use the test's `holder.qnt` fixture and invariant declarations. Verify that the holder
   passes on both checkers (1,623 generated, 335 distinct, depth 11 on
   tlx) and that the witness ends `Passed` with `q_inv_NeverAtTheEnd` reported violated. Record
   the outcomes and counts on before updating ordinary clients and restoring submissions.
5. If any check fails or cannot be verified, immediately re-hold admission and keep ordinary
   submissions blocked. Settle or cancel all outstanding new-pin smoke jobs, including any
   queued or paused jobs, and verify that every smoke job has ended before restoring the previous
   runner. Keep admission held until the previous runner is ready, then restore service with
   the previous clients and record the rollback on.

### A deploy that worked (2026-11-17, `main` at `d7b7e91`)

From a checkout of `main`, with the images above present. These are the commands of the
acceptance. It ran them as a runner with a name and volumes of its own
(`WRQ_RUNNER_CONTAINER=wrq-runner-104` and the `WRQ_RUNNER_STATE_VOLUME` and
`WRQ_RUNNER_CONFIG_VOLUME` variables) only because the owner's runner was already up on the
host; a host's one runner leaves all three unset:

```sh
# No client yet, so the recipes below use pve, whatever a config file says (WRQ_CONTEXT=NAME overrides)
just runner-image 104a # about 3 minutes on pve; the tag must be new
export WRQ_RUNNER_IMAGE=localhost/wrq-runner:104a WRQ_RUNNER_CONFIG=examples/mgr-host/host.toml
just runner-up # prints the [tla] identities it added to the config
cargo build --release -p wrq-cli && install target/release/wrq tmp/wrq
tmp/wrq config set context pve # once per machine; see "Read status"
tmp/wrq status # exit 0; no rows on a new runner
```

Use a client built from the same `main` as the runner image: a newer client answers
`unknown vm verb` for verbs its runner lacks (`wrq tla series` and `wrq tla runs` with an image
built before they were added). A second runner on a host is for an acceptance like that one, not
for normal use: `just runner-up` always starts `--host pve`, and a runner's ledger and status
are per host name, so a second one needs that argument changed by hand.

### Expose the page

The coordinator serves the wrq page and `/api/...` on port 8080 (`WRQ_HTTP_ADDR`). `just runner-up` publishes it through
Traefik when `WRQ_RUNNER_HOST_NAME` is set; without it the runner joins no shared network and publishes nothing, so a
second (test) runner never takes the name.

```sh
WRQ_RUNNER_HOST_NAME=wrq.pve.local just runner-up # https://wrq.pve.local
```

With the variable set, the runner container joins the Docker network `WRQ_RUNNER_NETWORK` (default `exposed`, the network
Traefik shares with the other tenants) and carries Traefik labels besides the `wrq.managed` and `wrq.runner` ones: a
`websecure` router with `Host(<name>)` and TLS on service port 8080, and an `http` router on the same host with the
middleware `to-https@file`, which redirects to https. The router name `WRQ_RUNNER_ROUTER` (default `wrq`; the http one is
`<router>-http`) **must be unique per runner**, or two runners' labels collide in Traefik: a second exposed runner sets
its own, with its own host name.

Two things must exist first, and `runner-up` creates neither: the DNS record for the host name (pointing at the Traefik
host), and the shared network, which Traefik owns. Redeploy as usual (`runner-up` with the same
variables, then restart the unit); the labels are part of the unit, so a rewrite without them unpublishes the page.

#### Opt in to the private replay backend

In the coordinator container set `WRQ_REPLAY_HTTP_ADDR` to a private bind address, for example
`0.0.0.0:8081` inside the container. Do not publish that port. After checking the backend on the
Traefik network, add a higher-priority rule on the same TLS host for ``Path(`/api/v1/client/replay`)``
and ``(Method(`GET`) || Method(`HEAD`))`` only, forwarding to the private port over HTTP/1.1. Leave the existing
route and port 8080 in place for all other requests and direct clients. Remove the replay rule
first to roll back. Unset `WRQ_REPLAY_HTTP_ADDR` (or leave it empty) at the next restart to stop
the private listener.

## Forgejo CI through wrq

**Filtering Docker socket.** New one-jobs mount a per-job socket in `/run/wrq-ci`, not the engine socket. The forge table's `docker_socket` still names the real upstream on the engine host. wrq maps it through its own mounts, and refuses to start one-job if the filter cannot start. It sets the current ledger cpuset on each Docker-compatible container create; it rejects explicit cpusets, privileged creates and host namespace requests. Other Docker calls still reach the upstream engine; this is not an authorization boundary. Recovery can rebind the path for new connections, but it does not preserve open streams. A live switch can fail a one-job even if its container survives; drain Forgejo one-jobs before switching.

The runner can move a filtered CI job's existing task containers (including `docker://` steps), and later creates inherit the new cpuset. A move defers while a create is in flight, even if its caller disconnects. If the engine's create or cpuset update outcome cannot be confirmed, the job cannot move for the rest of that attempt, including after a runner restart. `lend_ci_as_pool` allows CI jobs on a single host to use the lent pool when tests admission refuses them. It defaults off and requires `lend_tla_as_pool`. Turning it off stops new CI borrowers; running ones are still reclaimable.

### Roll out CI lending on pve

1. Follow the [fallback-compatible host config procedure](#fallback-compatible-host-config).
   Leave `lend_ci_as_pool` absent until the running build, every eligible volume fallback,
   and the binary in the runner image understand it.
   On the single host, keep `lend_tla_as_pool = true`; the tests pool comes from `[cpus] general`.
2. Add `lend_ci_as_pool = true` at the top level of `host.toml`, then apply it with `wrq reload`.
   Verify the active Config page. A CI job still tries the tests pool first; when it borrows,
   Hosts shows its name and workflow in the lent pool. The Job page and `wrq status` report its
   reservation separately from CPU placement, which can be pending or unknown. They also show
   the time and destination CPUs of its latest confirmed move, if any.
3. Compare TLA and Quint waits with the pre-rollout baseline. Watch the waiting reasons for reclaim
   failures, `Failed reclaims` in Stats (each failed retry counts), and 10 s and 60 s lent-pool
   load on Hosts. A sustained rise in model waits or reclaim failures is a reason to turn it off.
   `reclaim deadline exceeded` means a selected reclaim has waited at least 60 seconds with no
   usable confirmation, including time waiting for a direct lent start. Check the named runner
   and borrowers for a stuck create or failed cpuset update. The model stays queued or frozen;
   retries may still succeed. Do not free the IDs or force a thaw. An ambiguous direct lent
   create still requires a verified host reboot and fresh cleanup.
4. Remove the key (or set it to `false` on a compatible build) and run `wrq reload` again.
   No new CI job borrows; existing borrowers keep running and can still be reclaimed by a model
   job. Before rolling back to a build that does not understand the key or CI borrowers, remove
   the key and let those borrowers finish.

The cutover of: wrq polls Forgejo and runs each waiting
job in a `forgejo-runner one-job` container job, sized by its `runs-on` labels (`cpu-4`, `mem-8`), instead of
the daemon `forgejo-runner` unit. [examples/mgr-host/host.toml](../examples/mgr-host/host.toml) describes
the legacy `[forgejo]` table; migrate it to `[forges.forgejo]` only as part of the
[named forge cutover](#named-forge-config-cutover). The owner creates the two secrets it names.
No token appears in a ticket, a log or a file of the repo.

**Cancelling in Forgejo.** When a CI job is still queued in wrq, the next complete poll
cancels it and removes it from the queue if its handle is no longer waiting (including when
another runner took it). For a running job, cancel the workflow in Forgejo. A connected
one-job sees the cancellation on its next report, stops the workflow and exits. wrq cleans up
and reads Forgejo's `cancelled` conclusion. An ended wrq job is unchanged.

#### Guarded runner restart

On the Podman host, in the wrq checkout as the account that owns the unit, run `just runner-restart`.
It uses the account's local Podman socket, not the client's Docker context or HTTP URL.
Set `WRQ_RUNNER_CONTAINER` or `WRQ_CI_SOCKET` if the unit or socket has a non-default name or path.
The command takes or reuses a durable manual queue hold before checking jobs. If any Forgejo
one-job is running or stopping, it names the jobs and refuses to restart. Let them finish and
retry without releasing the hold. Do not run concurrent queue or unit maintenance during the restart.

The command confirms the replacement runner is ready and the same hold is still in force.
It never releases the hold, even if it refuses or cannot confirm readiness. After verifying the
intended build and configuration on that runner, use `wrq queue release` against its coordinator.

A direct `systemctl --user restart` or a crash bypasses the guard. For a planned restart, use
`just runner-restart`; if it cannot confirm a non-expiring manual hold and an active-job list
that includes already-admitted jobs still starting, stop. A drain notice from `wrq queue status`
is not proof: it can omit an admitted job whose attempt has not yet been observed. Also,
`wrq queue hold` can leave a pre-existing deploy hold in force, and that hold may expire.

A surviving one-job is recovered, not started again. Recovery can reopen its filtering socket,
but cannot resume an active Docker stream. If no terminal Forgejo conclusion is available after
local cleanup, wrq ends in error and keeps any local interruption reason. Check the workflow in
Forgejo before rerunning it.

**Lost host.** After the contact grace, wrq ends the job `error: host lost`; Forgejo may still
show the task as running. The host might still be executing. wrq has a read-only API token,
and Forgejo's workflow cancel affects the whole run, not just the lost task. wrq neither uses
that endpoint nor writes a result on behalf of the disconnected one-job. Open the workflow in
Forgejo; if it is still running and should not continue, cancel it there before rerunning.
A late runner reply does not change the ended wrq job. A one-job that reconnects after Forgejo
has cancelled the task cannot replace the cancellation with its own result.

These cases were tested with Forgejo 16.0.7 and forgejo-runner 13.2.0; see.

A poll is complete only when every configured route succeeds and parses, credentials and config
stay unchanged, and each response has fewer than 50 records. In Forgejo 16.0.6 (source commit
`1aa13944143b3bc4312607239a68da23512d5ce3`), both the admin and repository routes call
`shared.GetActionRunJobs`, which sets no page size; `db.Find` limits only positive page sizes.
At 50 records wrq reports an incomplete poll, places listed jobs but cancels and expires nothing.
Failed polls do not advance handle expiry.

The table uses `scope = "instance"`: wrq asks the
instance's admin route for waiting jobs once per interval and an **instance runner** takes them, so every
repository, present and future, is served without a repository list or a new registration. (`scope =
"repositories"` with a `repositories` list is the older form: one request per listed repository, a token of
their owner and a runner registered for them.) The admin route names a job's repository by id only. While
resolution is pending, `wrq status` and `wrq ls` show `forgejo repo-<id>`. After the one-job starts,
an early log message can supply `forgejo owner/name` without repository access. A successful repository
lookup takes precedence, with the short commit, run number and ref where available.

| Podman secret | What it holds | Where it comes from |
| --- | --- | --- |
| `wrq-forgejo-token` | a read-only API token | Forgejo UI, user settings, Applications: a **site administrator** token with `read:admin` for the instance waiting-jobs poll and `read:repository` to resolve CI jobs' repository names through the API (without it, early one-job logs supply names after start when available). A missing admin scope is refused with `token does not have at least one of required scope(s): [read:admin]` |
| `wrq-forgejo-registration` | the runner's registration as the UI gives it: the `server.connections` YAML with `url`, `uuid` and `token` | Site Administration, Actions, Runners, Create new runner: an **instance** runner, not a repository's |

The owner's steps are four, and no `register` command: make the API token, create the runner, save both as secrets,
check them. On pve as the Podman account (`read -rs` keeps the token out of the shell history; paste the runner's YAML,
then end the input with Ctrl-D):

```sh
read -rs T && printf %s "$T" | podman secret create wrq-forgejo-token -; unset T
cat | podman secret create wrq-forgejo-registration -
WRQ_RUNNER_SECRETS="wrq-forgejo-token wrq-forgejo-registration" just runner-up
podman exec wrq-runner wrq forgejo check
```

Run `wrq forgejo check` in the runner's container, where the secrets are mounted. It requires exactly one
`kind = "forgejo"` table; with zero or several Forgejo tables, it exits before checking anything.
It says which format the registration is, which instance and runner uuid it names (never the token),
and whether the instance accepts the API token on
`GET /api/v1/admin/actions/runners/jobs`: `ok`, or Forgejo's error as it is (`HTTP 401: token does not have at least one
of required scope(s): [read:admin]`, `HTTP 404`, a TLS fault). With `network` set in the forge table it also says whether the
host of the registration's address (what a one-job dials, which need not be the `api_url`'s) answers on that network (`reach: git.pve.local answers on network forgejo (container traefik): reachable`,
or `no such host` when no running container there has the name or alias, or Docker's error for a missing network): the
one-job joins that network, and the API line alone only shows what the runner's own container sees. It tests the network's
DNS only: an `extra_hosts` entry for the host (which the one-job and its job containers resolve through `/etc/hosts`) is
not looked at. It starts nothing.
Exit status 0 means every check passed. A `.runner` file from an older `forgejo-runner register` still works as the
registration secret in place of the YAML.

**Labels.** Nothing to set in the UI, and none in the secret: the secret is the connection only (`url`, `uuid`,
`token`), used as Forgejo gave it. The labels come from the forge table in the host config: `job_label` (`wrq-ci`),
`cpu_values` and `memory_values_gib` (`cpu-N`, `mem-N`), each on the job image `job_image` (default
`docker.io/library/node:lts-trixie`; pve's example sets `wrq-job:current`). The short name resolves locally to
`localhost/wrq-job:current` on pve's Podman. Follow the [job image rollout](#roll-out-the-generic-job-image)
before moving this alias; the host config need not change on each update. Keep the runner's `force_pull` false to use the local image
without a registry pull. wrq writes the labels, with the connection, into the one-job's config, so the runner
announces them to Forgejo and `runs-on: [wrq-ci, cpu-4, mem-8]` finds them (the first scratch workflow confirms
it). A `.runner` registration without `labels` gets them the same way, as `runner.labels` of that config, and is still
copied beside it as `/data/.runner` (the runner reads no labels from that file). A registration with labels of its own
keeps them in place of wrq's.

**Reaching Forgejo.** pve's Forgejo has a private name (Traefik's alias `git.pve.local` on the `forgejo` network) and a
certificate of the home LAN CA, and the compose project of a one-job knows neither. Three keys in the forge table give the
one-job and the containers its runner creates what the daemon runner has (nothing is hard-coded: a host without the keys
is unchanged): `network` (`forgejo`), a Docker network the one-job joins besides its own; `extra_hosts`
(`["git.pve.local:host-gateway"]`), written as `extra_hosts` of the one-job and as `--add-host` options of every
container the runner creates; and `ca_file` (`/srv/podman/traefik/certs/ca.crt`, a path on the Podman host), mounted
read-only into the one-job (with `SSL_CERT_DIR`, so the runner trusts it) and as `/etc/home-lan-ca.crt` into every
container the runner creates, whose `runner.envs` get `NODE_EXTRA_CA_CERTS` and `GIT_CONFIG_*` (`http.<instance>/.sslCAInfo`)
for it. An unreachable instance shows as `unavailable: dial tcp: lookup git.pve.local...: no such host` in the one-job's
log. With exactly one Forgejo table and `network` set, use the `reach:` line from `wrq forgejo check` to check
before a job starts. The CA path is automatically allowed in the runner's `container.valid_volumes`.

**Workflow volumes.** The forge table's `valid_volumes` defaults to an empty list; pve's example allows
`cargo-registry` and `sccache`. These are shared by every repository and all jobs at once; both
caches support concurrent builds. Any workflow that names an allowed path or volume can mount it
read-write, so allow only sources trusted to every repository.

The unit mounts the secrets at `/run/secrets/<name>` with mode 0600 when `just runner-up` is told to (the
`WRQ_RUNNER_SECRETS` line above), and they must exist when it starts, so create them first.

Without the variable the unit mounts no secret and the poll reports that it cannot open the token file
(once per change, not every interval). Only a job that also asks for `job_label` (`wrq-ci`) is taken, so the
daemon runner keeps every other job: a scratch workflow asks for wrq with `runs-on: [wrq-ci, cpu-4, mem-8]`.
The example offers `cpu-1`, `2`, `4`, `8`, `16` (pve has 16 general CPUs, so `cpu-16` takes all of them) and
`mem-2`, `4`, `8`: `[container] memory_cap` clamps a CI job in the tests pool to 8 GiB, so a `mem-16` label would run
with 8. A label outside the offered values leaves the job waiting with a reason; raise the cap and the
`memory_values_gib` together to offer more.

### Cut over, and roll back

After the acceptance (step 3) and the reboot check of,
as the Podman account on pve. Move each repository's workflows to wrq by adding `wrq-ci` and the profile to their
`runs-on` (`runs-on: [wrq-ci, cpu-4, mem-8]`), then stop the daemon runner and leave its unit file in place:

```sh
systemctl --user stop forgejo-runner.service
systemctl --user is-active forgejo-runner.service # inactive
```

Roll back with one command, and revert the `runs-on` change of the workflows if they should go back:

```sh
systemctl --user start forgejo-runner.service
```

The daemon runner is generated from its Quadlet unit and comes back at the next reboot, but it takes only jobs
whose labels it serves: once the workflows ask for `wrq-ci` it finds none. Remove the unit file only after one
working day without a problem.

## Read status

On the client, use a Docker context named `pve` whose endpoint reaches the runner account: on pve
itself the podman user's socket (normally `unix:///run/user/<uid>/podman/podman.sock`), from any other
machine `ssh://podman@<host>`. Configure the HTTP address once with
`wrq config set url https://wrq.pve.local`. Version, status, ls, queue status, capabilities,
runs and series then read over HTTP. Container, TLA and Quint submit, cancel, priority, pause, resume, freeze,
unfreeze, hold, release, queue hold, queue release and reload use HTTP too. `wait` follows output
over HTTP; a foreground `run` renews its lease over HTTP while following. `wrq client hosts` is
HTTP-only, with no exec verb, by design; the topology spec's possible later exec access is
unscheduled. With no URL, or when the first HTTP connection cannot open,
the other HTTP-capable calls use
`docker --context pve exec -i wrq-runner wrq vm...` over the context. After an HTTP connection opens, a lost response is retried over HTTP within the reconnect
window rather than falling back.

The context and the container name live in one config file for the machine, shared by every shell,
Worker and script: `$XDG_CONFIG_HOME/wrq/config.toml` (default `~/.config/wrq/config.toml`) with the keys
`context` (default `pve`), `runner` (default `wrq-runner`) and optional `url`. **Run `wrq config set context pve` once
per machine**; `wrq config set runner NAME` does the same for a runner container with another name (a
second runner on the same Docker host). A setting comes from the first of: the `--context` flag, the
environment (`WRQ_CONTEXT`, `WRQ_RUNNER_CONTAINER`; for one-off overrides and tests), the file, the default.
The client read URL comes from the file only; `WRQ_URL` is separate and used by MCP and self-update.
`WRQ_CALL_SECS` and `WRQ_RECONNECT_SECS` override the ordinary 10-second call limit and
600-second reconnect window; `WRQ_POLL_MS` sets the retry interval (default 500 ms).
Submissions, detailed status, unpaged Docker exec lists and other slow operations have
[separate bounds](../crates/wrq-cli/README.md#client-transport). The shorter call limit
does not shorten foreground lease grace.

```sh
wrq config show # context = pve (from file /home/me/.config/wrq/config.toml), runner = wrq-runner (from default)
wrq config check # does the context's daemon have the runner container? names the containers it does see if not
```

When the runner is not found, every command says so with the context, where it came from, the daemon it
points at and the fix (exit 69), instead of Docker's bare "No such container". `just ci`, `just runner-*`
and `just docker-clean` read the same file through `wrq config show --json`; `WRQ_CI_DOCKER_CONTEXT` still
works as an alias of `WRQ_CONTEXT` and is deprecated. Start a second runner with the same container name:
`WRQ_RUNNER_CONTAINER=NAME just runner-up`. A pool host entry names its
container with its `container` field (see the pool operator guide).

```sh
wrq status
wrq status --all --json | jq '.[] | {
  id, name, phase, outcome, cpu_ids, attempt, fault
}'
wrq wait JOB_ID
```

`status` and `ls` default to the current git worktree; `--all` includes everyone.
Text rows are `id name phase project worktree [outcome]`. `Queued` waits for CPUs
or memory, `Running` has an admission (its compose start may still be in flight),
`Stopping` is cancellation in progress, and `Ended` has its final outcome.
`cpu_ids` lists the exclusive CPUs of a TLA or Quint job or a container job borrowing exclusive TLA
CPUs, including the CPUs used by its sidecars (`wrq status --all --json | jq '.[] | select(.phase == "Running" and (.cpu_ids | length) > 0) | {name, cpu_ids}'`).
No id from 0 to 3 may appear, and none above 15. A test in the tests pool has `cpu_ids` empty: it shows
`pool limit N CPUs`. In JSON, `admitted.cpus` is N and `admitted.pool_size` is the pool's size. The
public API does not report a pool mode.
Use JSON for assigned `cpu_ids`, `attempt.host`, memory limit and sampled usage
(bytes; CPU use is thousandths of one CPU), timestamps in Unix milliseconds,
steps, diagnostics, and observation `fault`s. An attempt can be null before its
start returns. A fault can retain the admission until cleanup is safe.

`wait` replays retained logs with stdout/stderr separate (for a job with sidecars only the
main service's lines; `--sidecars`, on `wait` and `run`, adds the sidecars', which is where a failing
database's log is), prints progress and the
outcome explanation to stderr, and exits with the job's code: passed 0, failed
the container's code, oom 137, timeout 124, cancelled 130, error 70. A TLA or Quint job that
violates a property it should hold ends `Unexpected` and exits 1, with the violated property
named on stderr: `unexpected result: expected all properties to pass; Error: Invariant
AtMostOneHolder is violated. (exit 1)` (for a Quint job the name is `q_inv_<Name>`); a
configuration that declares `must fail` passes when it does. A paused check exits 75.
`wrq status <id>`, `wrq ls --paused`, and the exit report from `wrq run` or `wrq wait` say
what stopped it, who should act, the next command, and what stays if nobody acts. Only the
job owner should run that command, from the submitting worktree. A check stopped at a time cap
gets a longer timeout, for example `wrq tla resume JOB_ID --timeout 40m --size medium`; a
check interrupted by a restart can resume with its saved settings. After a failed resume, the
report gives a fresh-run command for a medium or big check with saved inputs, for example
`wrq submit --from JOB_ID --size medium`. It uses the original declaration and packaged model
and retires the paused check only after the new attempt is accepted. Do not cancel first.
Use `wrq cancel JOB_ID` if you do not want a fresh run; it is the only option shown when the
size is small or unknown or the saved inputs are unavailable.
The checkpoint does not expire while the job stays paused, though logs may expire. Resuming
recovers the checkpoint and continues the level series (`wrq status --json`, `attempt.level_series`).
Plain `wrq status` and `wrq ls` keep the phase column (`Paused`, `AtCap`, `Interrupted`,
`ResumeFailed`) and show the same four lines beneath the row. `wrq ls --at-cap` shows only cap stops.
For scripts, `wrq ls --json --paused` still requires `--at-cap` to include cap stops. The page
counts only cap stops as "needs a decision"; the Stats page and `wrq tla runs` still count
`paused` and `at_cap` separately. Interrupting
`run` requests cancellation; interrupting `wait` leaves the job alone. `run` and `wait` print
a queued status at the start and every 10 s (`WRQ_PROGRESS_SECS` overrides this), print new logs
as they arrive, and print no progress while running. Over HTTP, between replay calls they sleep
1 s, 5 s after a minute of inactivity, and 10 s after five minutes; queued-to-running and
new output reset the interval, and retained output drains without a sleep. Use `wait`
again to observe completed cleanup after cancellation. Usage errors are 64 and
connection errors 69. For submission, reconnect, storage and retention details see
the [coordinator notes](../crates/wrq-coordinator/README.md).

### Hold the queue before a restart or a deploy

Queue reads, including `wrq queue status` and `wrq ls --all`, are open to agents when needed.
Queue-level controls (`wrq queue hold`, `wrq queue release` and `wrq reload`) are for the owner or Manager only;
this is an operator rule, not an enforced credential. See [job control ownership](job-control-ownership.md)
for the current worktree check, its limits and the refusal inventory.

Before enabling Manager job control, read the [fallback-compatible host config warning](#fallback-compatible-host-config).
Set the top-level `manager_credential_file` in the coordinator's host config to a runner-only, read-only secret (runner-owned, mode 0600, like the Forgejo token).
Provision the same long random value in a private 0600 file on the Manager's client, outside all
worktrees, and give the CLI only its path. Enabling this setting disables the page's cancel,
pause and resume controls; use the [Manager CLI controls](job-control-ownership.md#manager-job-controls)
instead. Rotate by replacing both files; wrq reads each when
needed. A job with the container daemon socket or an external host mount can read host files,
the Manager credential included; do not give such access to untrusted jobs.

`wrq queue hold --reason "deploying 3f2a9c1"` stops the whole queue (every host of a pool, no host
argument): no new job starts, the running jobs, and the frozen and paused ones, carry on, nothing is
cancelled, the queued jobs keep their order, and a job submitted meanwhile is accepted and waits.
The hold is in the coordinator's stored state, so it stays through a restart of a runner or of the
coordinator, a runner that joins or comes back, and `wrq reload`. `wrq status` says on stderr
`wrq: queue held since 14:02:11 UTC (3m ago): deploying 3f2a9c1`. Wait for the running jobs to
finish, or cancel the ones that must not be waited for, then restart; `wrq queue release`
lets the queue start jobs again, in order. Holding a held queue keeps the first hold, and releasing a
free queue is harmless. The same controls are `POST /api/queue/hold` (body `{"reason": "…"}`, optional)
and `POST /api/queue/release`, answering `{"queue_hold": null}` or `{"queue_hold": {"since_ms", "reason"}}`.

`wrq queue status` says whether the queue is held and what a restart waits for, held or not: the running
jobs (`job-1 gate on pve: ran 5m00s of 45m00s, 40m00s left`) and `the hosts are idle within 40m00s`, the
most time any of them has left against its cap, or `nothing is running: a restart loses no job`. The cap
is the longest a job runs (a container job's declared timeout, a model check's time cap), so most jobs end
sooner and the restart may come earlier; a job past its cap shows `0s left` and is stopped by its runner
within moments. Frozen jobs do not run and are not listed. The same is `GET /api/queue`.

The web page has the same switch: the pause button in the top bar ("Hold the queue"; it asks first and
takes an optional reason) and, while held, a banner across the top of every page with the time, the
running and waiting counts and the reason, and a Release button (one click, no question), and under them
the same drain: when the hosts are idle at the latest and each running job against its cap. Every queued
job then waits for "queue held" first, whatever else it lacks, and the Hosts page marks every host.

Prepared Compose builds share a tag only within a runner: `localhost/wrq-build/<instance>:<key>`. A second runner on the same engine builds its own result for that key. Declared base images still use their versioned tags; this change leaves legacy `localhost/wrq-build:<key>` tags in place.

This slice adds the durable prepared image claim store, but real jobs do not write claims until readiness and start are wired to it. Once wired, the store can preserve a Starting claim across a runner stop; neither its age nor an empty container listing proves creation settled. This slice does not enable removal or change existing eviction.

### Pool cutover for prepared Compose tags

For an upgrade or rollback across this tag change, a runner must not switch tag
layouts between an image check and the start that uses it. The owner or Manager
must do the following instead of switching runners with admissions open:

1. Run `wrq queue hold --reason 'prepared Compose tag cutover'` against the
   coordinator. Confirm the hold and that recovery has finished in `GET /api/status`
   (`queue_hold` is present and `recovering` is null). Check the coordinator's
   **unfiltered `GET /api/jobs?all=1`** response: require a successful HTTP response
   with a valid JSON array and no `X-Wrq-Next-Before` header. Do not proceed if any
   row is `running`, `stopping`, or `frozen`. Pending starts appear as `running`
   even before the runner reports an attempt. An empty `wrq queue status` drain
   is not sufficient: it omits those starts. Treat a failed, incomplete or unknown
   response as not drained. Do not switch while any runner is unreachable or any
   start has an ambiguous result (for example, it lost contact after dispatch);
   first confirm on the affected runner that the start has settled.
2. Keep the hold in place while switching the affected runners. Check the
   running version through each affected runner's own endpoint, not just the
   coordinator's endpoint.
3. Restart the coordinator process **after the last runner switch**, even if its
   own version did not change. This discards in-memory image probes and readiness;
   restarting a remote runner alone does not. If another runner switches across
   the tag change, restart the coordinator again before releasing the hold.
4. Repeat the status and full job-list checks from step 1. Only then run
   `wrq queue release`. Queued Compose builds get a fresh image check on the
   selected runner before admission.

### Stop a stuck image build (canary only)

An image build is never stopped by a timer. `wrq status` shows `no output for N` when a waiting
build has been idle for at least a minute. Do **not** use ordinary HTTP status to select the stop
target. Use the same explicit Docker context and coordinator container in both commands (and the
same `--host HOST` on both when selecting a runner in a pool):

```sh
wrq images build --target CONTEXT/CONTAINER status
wrq images build --target CONTEXT/CONTAINER stop FULL_BUILD_KEY
```

`status` lists active keys and idle times on the selected runner. Stop acts on the active generation
for that key, shared by all its requesters. A successful reply reports the accepted `cgroup.kill`
write on the owned slice, verified emptiness and terminal engine rejection for that generation.
A step may have exited before the write; the reply does not prove a process received a signal.
It reports whether slice removal was confirmed. Stop does not delete images or logs. A lost reply
from either the coordinator or the runner is not retried: a fresh request could stop a replacement generation.

#### Enable or roll back the canary

The Manager installs the updated [host quota helper](#install-the-cpu-quota-helper) and restarts
`wrq-cpu-quota.service` as the Podman account. In the **isolated canary runner** container only,
with the helper socket mounted as above, set
`Environment=WRQ_IMAGE_BUILD_CANARY_SOCKET=/run/wrq-cpu-quota/control.sock` in its Quadlet's
`[Container]` section, reload systemd and restart that runner. Do not set it on a runner serving
ordinary builds. The variable is read at startup; without it, even with `WRQ_CPU_QUOTA_SOCKET`
set, builds use the ordinary path. Existing builds do not acquire containment retroactively.
A missing or old helper, uncontained build, or missing engine proof cannot confirm a stop.

For, the Manager starts one deliberately
stuck canary build after enabling the variable, verifies the step's actual cgroup is under its
`wrqbuild<hash>.slice/run` (the runner journal binds the slice to the key and generation), uses
the commands above, and checks that no step processes remain. On record actual placement,
the accepted kill write, verified emptiness, same-generation terminal rejection, and cleanup
separately. Podman 5.4.2 forwarding `--cgroup-parent` to Buildah is not live proof.
Settle the build or arrange recovery before removing just the canary setting and restarting its
runner. Leave the attempt CPU quota setting, socket and helper in place.

#### Recover a retained build slice

On Podman 5.4.2 killing the Docker client can leave a `RUN` step alive. `--force-rm` requests
intermediate container cleanup on normal build exit, not on a lost client. After an unknown result
or a refused drop, use the runner and helper journals to identify the exact slice for the key and
generation. `systemctl --user show <slice> -p Description -p Transient -p ControlGroup` must
identify a transient `wrq image build` slice with the logged identity. A missing container or an
empty `cgroup.events` between steps does not establish that the engine stopped. If settlement is
unknown, isolate the canary and establish engine quiescence before cleaning up; leave the slice
alone if that cannot be verified. Once the engine cannot start more steps for that generation and
its slice is empty, stop only that user slice (`systemctl --user stop <slice>`). Never sweep
all build slices or remove a populated or unverified slice.

## What stays on the host after a run

After a job ends, wrq removes what it created for it:
its containers (and their writable layers), networks, anonymous volumes and the images it built; a declared
persistent volume stays. What remains in the state volume is bounded as follows. The optional
`[retention]` table in `host.toml` accepts `attempts = "72h"` and `archives = "72h"` (the defaults).
A build predating the table rejects it as an unknown field. Leave it absent until both the running
and baked fallback builds accept it; no config edit is needed for the defaults. Changing
`retention.attempts` requires a runner restart; a reload that changes it is refused. A sweep that
removes entries reports what it removed and estimated bytes freed. Link sharing can make the actual
space recovered smaller.

- **The attempt directory** holds the log and declared outputs. The combined service removes it
  once the coordinator has confirmed the exact attempt ended and its job has been ended for at least
  `retention.attempts` (default 72 hours). All attempts of a queued, held, running, or paused job
  stay. Split runners skip directory pruning pending.
  Directories that predate this change and have no coordinator record are not proof of an ended job.
  After pruning, the job page keeps the result and reports the log expired; `wrq wait` (including
  `--replay` over HTTP) keeps the verdict and exit code, with an expiration notice instead of logs.
  Stats reads the ledger and metric store, not the attempt log.
- **A TLA or Quint job's copied engine state** (`outputs/state/scratch`, `recover`, `emit`) is removed when
  its containers are cleaned up; maintenance (every three minutes and at startup) removes it from attempts that
  ended before that. Its engine log, facts and series files stay with the record.
- **A job's input** (`archives/<hash>` and `archives/<hash>.tar.gz` on the coordinator, and a runner's own
  copy on its host) can be pruned once unreferenced and older than `retention.archives` (default
  72 hours, from modification time). Identical inputs share one copy. Queued, held and running jobs
  pin their inputs, as does a paused job that can resume. An ended job's content id does not pin
  its archive.
- **A checkpoint** (`checkpoints/<attempt>`) stays only for a paused job, and a job keeps one: the newest
  complete. When a resumed attempt ends with a complete checkpoint of its own, the earlier one goes at the
  next maintenance pass (within about three minutes); until then, and while the resumed attempt runs, the
  old one stays, because it is the resume point if the new attempt ends without a complete one (an
  attempt that does never removes the last complete checkpoint). A job that fails, errors, times out, is
  cancelled or passes holds none, and the next sweep removes the snapshot. `wrq status --json` shows what
  a job's checkpoint holds as `checkpoint_bytes`.

A paused job is the only thing that holds large data on purpose: `wrq cancel` it, or resume it to completion,
to give the space back. To see what a host still holds, run `du -sh /var/lib/wrq/attempts/*` in the runner
container (`docker --context pve exec wrq-runner du -sh /var/lib/wrq/attempts/checkpoints/*`).

## Disk use and the free-space floor

The runner reports the free space of the filesystem that holds its attempt directories
(`/var/lib/wrq/attempts`) and, when it can see it as a path, the one that holds the Docker root; on pve
both are the `pve-podman` volume, so there is one entry. The coordinator asks every five seconds.
While a reported filesystem has less free space than its floor, the host admits **no new job**: a
queued job waits `disk space` for that host (`wrq status` shows `waiting for disk space on pve`) and the
coordinator places none on it, so a job goes to another host of the pool that has room. Running, frozen and
paused jobs are never touched, and the host takes jobs again on the next report that shows room. A runner
that sends no free space (an older one, or `df` failing) leaves the host unguarded.

The floor is the larger of a size and a share of the filesystem, set in the host config
([examples/mgr-host/host.toml](../examples/mgr-host/host.toml)); the defaults are shown:

```toml
[disk]
min_free = "50GiB"
min_free_percent = 10
```

On the 590 GB pve volume 10% is 59 GB, so the floor is 59 GB; on a 200 GB volume it is 50 GB. Restart
`serve` after editing it, as for the rest of the file. The owner confirms the defaults.

For job disk attribution, one guarded filesystem is assumed to hold all Docker-managed storage
(as on pve). With several guarded filesystems, paths must be mapped before attribution is possible:
`storage_mounts = [{ host = "/var/lib/containers", container = "/host-storage" }]` in `[disk]`
maps a host path to its read-only mount inside the runner. Both paths must be absolute, and neither
host nor container paths may be duplicated. The operator must provide the read-only mount; wrq does
not mount it. Without a mapping or when the mapped path traverses a symlink, attribution is unknown.
This setting prepares attribution; sampling
and displaying per-job disk use are separate work.

Optionally set `device = "nvme0n1"` in `[disk]` to sample that `/sys/block` device's written sectors hourly. The UTC-day totals survive a runner restart; each observed delta belongs to the day of the later sample, and a lower counter starts a new baseline. An absent device disables sampling. `daily_write_warn = 6` sets the warning threshold in decimal TB. `wrq hosts` and the Hosts page show today's observed total and the sample-aligned approximate 24-hour total; unknown readings are not reported as safe.

To read the disk use:

- **The Hosts page** shows `disk <n> GiB free` in each host's header, with a `below the <n> GiB floor: no new jobs`
  badge while it is short. The same numbers are in `GET /api/hosts`:
  `curl -s https://<wrq page>/api/hosts | jq '.[] | {host, disk}'` gives `free_bytes`, `total_bytes`,
  `floor_bytes` and `short` per filesystem.
- **`wrq status`** shows the effect on the queue: `wrq status --all` lists a job that waits for the floor with
  `waiting for disk space on <host>`.
- **What holds the space** is read in the runner container:
  `docker --context pve exec wrq-runner du -sh /var/lib/wrq/attempts/*`, and for the Docker side
  `docker --context pve system df`.

What is removed after a run is listed above. **wrq's own gate never uses pve's Podman for its tests
:** the gate's container mounts no Docker socket, its `DOCKER_HOST` answers nothing, the tests run a
fake Docker, and the gate step `no-docker` fails a test that reaches for a real one. The few tests that need a
real engine are the `e2e` set: the owner runs them with `just e2e` on `orca:agents` (Linux x86-64),
with `WRQ_TEST_DOCKER_CONTEXT` naming its local Docker, not pve's Podman. The run removes what they
leave ([just/README.md](../just/README.md), "The e2e set"). Only the cleanup owner
of a run of the script gets the socket, and it runs no test.

### The disk cap of a running check

A running TLA or Quint check writes its scratch (`state/scratch`), its recovery copy (`state/recover`) and,
for Quint, its emitted model (`state/emit`) into the container's writable layer, tens to hundreds of GB for a
medium or big check that runs to its cap, and the floor above only keeps *new* jobs off a full disk
. So each size has a **disk cap** in the host config, counted over
those three directories together: **20 GiB for small, 60 GiB for medium, 150 GiB for big** in
[examples/mgr-host/host.toml](../examples/mgr-host/host.toml) (proposed by the Coordinator on 2026-11-21 after the disk-full of
2026-11-17; the owner can change the numbers):

```toml
[sizes.small]
disk_cap = "20GiB"
```

A size without `disk_cap` has no cap, so a host can drop one by removing the key; `wrq reload` applies a change to
jobs admitted afterwards, and a running job keeps the cap it was admitted with. The supervisor measures the
directories (the length of every file, for at most two seconds) every ten seconds, so a check may pass the cap by
what it writes in that time. At the cap it stops the engine at once, without waiting for a checkpoint:

- **with a complete checkpoint** the job is **paused**, kind `cap`, reason `at its disk cap of 60.0 GiB (60.4 GiB
  reached); checkpoint snapshot-3`. Resume it with a bigger size (`wrq tla resume <id> --size big`): the bigger size
  has the bigger cap, and `--timeout` does not move it. A big check can only continue once the host config raises
  `disk_cap` for big and `wrq reload` has applied it.
- **without one** it ends with `error: at its disk cap of 60.0 GiB (60.4 GiB reached); no complete checkpoint was
  retained`, and a Quint check still preparing its model is stopped the same way.

`wrq status` shows a running check's disk beside its states (`disk 12.3 of 60.0 GiB`), `wrq status --json` has
`admitted.disk_cap_mib` and `progress.disk`, and the job page's progress panel draws the same bar.

## TLA and Quint on pve: what to expect

Seen in the acceptance of (2026-11-17), on the
checker images above:

- A TLA job passes, fails with its invariant named, or pauses at its cap and resumes; each was
  run as a normal `wrq submit` and `wrq wait` under a `.wrq.toml`.
- tlx stops a run at its cap only at a checkpoint. The checkpoint interval follows the cap (a
  fifth of it, from one to ten minutes) and the engine is given one interval plus a minute after
  the cap to complete one. A search whose checkpoint cannot be written within that time ends
  `error: cap reached but no complete checkpoint was retained` (exit 70) and cannot be resumed.
  The acceptance run found a cap shorter than the fixed ten-minute interval unenforced
  (, fixed since); the huge
  searches (about 1.6 billion distinct states, and four of the ruex specs) were the ones that
  ended so in that run, before the interval followed the cap.
- A Quint model that ends in a state with no step fails with `Error: Deadlock reached.` unless
  its job sets `tlc_opts = ["-deadlock"]`, as the TLA kind does (8 of the 22 ruex Quint specs
  did in the acceptance run, before the option existed for Quint jobs; it was added by
, merged the same day).
- Submitting many large jobs at once keeps the coordinator busy for minutes; the client's calls
  can answer exit 69 meanwhile and recover.
