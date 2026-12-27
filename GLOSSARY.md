# wrq

A single queue that schedules every job developers, agents, and CI need to run on a host: TLA+ and Quint model checking and plain container jobs such as test runs.

## Table of Contents

- [Language](#language)
  - **A**: Attempt, Admission, Aging memory reservation, Actual room, Automatic symmetry (`autosymmetry`), Actor pre-check, Accept list, Acknowledged sequence
  - **B**: Build-to-attempt feed, Base image alias, Brake, Burst reservation, Bilateral capacity balance
  - **C**: Critical job, Container job, Cleaning up, CI run, CI profile, CI slot, CI cleanup owner, Compose image receipt, CPU quota helper, Compose override, Compose project name, Coverage, Claim issuance coverage, Container memory cap, CI freeze cap, Contended run, Counted use, CI container control, CPU topology, Core kind policy, Client config, Coordinator, CPU reservation, Content id, Checkpoint, CI job request, Container API proxy, CI cap, Comparable run, Capacity statement
  - **D**: Declared base image, Disk cap, Drain view, Direct lent start, Device writes
  - **E**: Elastic group, Elastic host, Ended-job summary, Ended-job projection, Engine log file, Engine log reserve, e2e set, Exclusive-CPU cap, Expected CPU use, Engine identity, Estimate, Expected start, Exit note
  - **F**: Foreground lease, Fenced successor, Fake Docker, Freeze, Freeze-ready, Forge name, Forge kind, Forge adapter, Forgejo handle, Forgejo scope, Forge source, Forgejo job source, Forgejo actor, Forgejo claim refusal, Forgejo task conclusion, Forgejo poll, Forgejo reach
  - **G**: Generic job image
  - **H**: Host enrollment, Host image report, Hold, Home CPUs, Host config, Host, Host state, Host-loss CPU hold, Host load, Host pressure, Historical CPU peak, History estimate, History cap, Host totals, HTTP route cost report
  - **I**: Image build, Image build generation, Image teardown grace, Image use, Image-use coverage, Image retention inputs, Image sweep, Image sweep reservation, Image prune fence, Install script, Instance id
  - **J**: Job, Job owner label, Job kind, Job file, Job tree, Job image cleanup preview, Job image cleanup apply, Job quota, Job environment, Job reference, Job label, Job meter, Job group
  - **K**: Kernel OOM evidence, Known-good build pin
  - **L**: Launch authorization, Log cursor, Log window, Lent pool, Load freeze, Ledger, Lost contact, Lent pool load, Level series
  - **M**: MCP server, Mgr identity, Manager credential, Main gate publisher, Metric store, Measured demand, Model non-start fence, Model
  - **O**: Outcome, Overload freeze, Overrun margin, Overcommit ratio, Overtake, Overbooking, Original selection, One-job no-task report, Observation
  - **P**: Peer allowlist, Peer policy selector, Peer queue, Placement lease, Placement preparation, Placement take-back, Placement expiry enforcer, Private replay backend, Preparation refusal, Pre-schema ledger backup, Privileged service, Prepared image claim, Pool intake reservation epoch, Priority, Pool, Placement generation, Pool load, Platform contract, Pause kind, Probe, Pool job source, Progress, Progress panel, Poll round
  - **Q**: Quiet moment, Queue hold, Queue snapshot
  - **R**: Rerun on loss, Replay cursor, Runner stop, Recovering, Runner launcher, Runner handover record, Runner version fetch credential, Runner version candidate, Runner update check, Runner update hold, Runner update ledger backup, Runner update intent, Runner update rollback, Runner image smoke check, Reserve, Reclaim, Reclaim deadline, Runner usage minute, Run figures, Ramp, Refused run, Runner endpoint identity, Runner registration, Registration reference, Run comparison, Runner fact, Run history, Run entry, Runner use
  - **S**: Site, Source archive receipt, Spill order, Steal claim, Steal placeholder, Supervisor, Settlement grant, Startup step, Staged runner version, Schema-changing runner version, Step, Sidecar, Selected job image, Start number, Slot, Size, Split job, Sample, State volume size, State split, Staged borrower, Start confirmation deadline, Start confirmation fence
  - **T**: Tools volume, Tools namespace, Tmpfs reservation, Tests pool, Typical duration, Thread CPU report
  - **U**: Upkeep identity fence, Unsettled volume-name reservation, Usage profile
  - **V**: Version switch, Volume margin
  - **W**: Working ledger, wrq labels, Workers, Written bytes
  - **`**: `wrq-tools-exec`

## Language

**Job**:
A unit of work submitted to the queue, run as one container. It has a kind, a priority and a CPU and memory demand, and it records the source that queued it (project name, worktree and the worktree's git branch, the short commit when detached). The pages show the project and the branch, and the directory's last two parts only for a job recorded without one.
_Avoid_: Task, run, build

**Critical job**:
A job submitted with `--critical` (`X-Wrq-Critical: true`) and authorized on API arrival by the host's `[critical]` allowlist (`projects`, `owners`, `repositories`, empty denies all). Not toggleable after submission. It runs ahead of all non-critical jobs regardless of numeric priority, bypasses non-critical CPU and memory reservations, blocks non-critical skip-ahead while waiting, and may join an idle lent pool even while a non-critical model job is queued.

**Job owner label**:
The name a submitting client records in `Source.owner` and the runner adds as `wrq.source.owner`
to the job's containers. It comes from `wrq config set owner NAME`, defaulting to the client
host's login name (`USER`, then `LOGNAME`), or the account from `id -un` if neither is set.
It is unverified on the local network and confers no permissions; the authenticated identity in
mgr-to-mgr RPC is the peer's key. Sharing a model job through another reference does not change
its recorded owner. Older jobs and Forgejo CI jobs have no recorded owner.

**Job kind**:
The type of a job. It decides how the job becomes a container job, what it asks of the host, how an ended attempt is settled and how its progress, logs and result are shown. Kinds are TLA, Quint (model checking only) and container, and all are built in.
_Avoid_: Job type, engine, lane

**Ended-job summary**:
The identifying, source, outcome, end-time and resource fields a list needs for an ended job.
It is distinct from the full job record used for job detail and replay.

**Ended-job projection**:
The typed fields and ordered child rows derived from an ended job for list and Stats reads.
A missing payload checksum marks the corresponding fields pending, not an absent job.
Schema 11 has a separate checksum for submission arguments and the job tree; schema 12 has
one for the exact meter timestamps, and schema 13 has one for the ended attempt's overload
freeze facts. Schema 14 tracks ordered ended-attempt steps separately; schema 15 tracks
aggregate memory per retained detail sample. Schema 16 tracks per-container memory within
those samples by sample position and container key. Schema 17 tracks the retained attempt's
frozen flag, runner instance, delivered pause request and OOM reason separately from job-level
facts. Schema 18 tracks retained run presence, identity, start and pause times, and package
hashes, excluding resumed time. Schema 19 tracks retained checkpoint presence, attempt,
recovery CPU count and fingerprint, and byte count independently of the computed checkpoint
thread count. Schema 20 tracks retained resume presence and size, reusing the existing
resume timeout and memory. Schema 21 tracks retained source archive receipt digests
(`archive_sha256` and `source_tree_sha256`). Earlier list and Stats facts stay ready during backfill.

**Supervisor**:
The process inside a TLA or Quint job's container that runs the checking engine, enforces the timeout and writes the facts about the attempt for the runner to read.
_Avoid_: Wrapper, agent, watcher

**Container job**:
The base kind: a compose project that wrq runs and limits, with one quota (CPUs, memory and a timeout) that all its containers share. Every other kind is a container job with extra knowledge about its inputs and results.
_Avoid_: Docker job

**Attempt**:
One execution of a job on its host, recorded durably so the runner can observe it after a restart.
A container job has one attempt unless it opts into **Rerun on loss** and its placement is fenced.
A TLA job keeps its content id across explicit resubmissions of noncacheable results. Its
current attempt number is committed before admission; each number has separate storage and
container labels, and the job's stable log URLs address its current attempt.

**Upkeep identity fence**:
Excludes a start from upkeep that can delete resources of the same attempt or reuse the same
Docker volume name. An inventory is just a list of candidates; upkeep checks the current owner
before removing by name.

**Cleaning up**:
The runner recorded the attempt's end; cleanup or final settlement is pending. The view no longer
shows live readings. The ledger still requires the same cleanup confirmation before releasing its
reservation.

**MCP server**:
`wrq mcp`: a read-only Model Context Protocol server on stdio for manager and planning agents. It reads the coordinator's HTTP API at `WRQ_URL` and offers the tools `wrq_status`, `wrq_hosts`, `wrq_job`, `wrq_log` and `wrq_history`; it changes nothing, and every write stays in the CLI.
_Avoid_: Agent API, bot

**Mgr identity**:
A coordinator's stable peer identity, given by the public key of its private identity key.
A peer's display name does not identify it.

**Peer allowlist**:
The trusted mgr identities configured at a coordinator, each with an accept policy and
capacity limits. This is separate from the pool's list of hosts.

**Peer policy selector**:
An opaque reference to a project or job for a peer's accept policy, scoped to the two mgrs.
It is not the local name or worktree path.

**Peer queue**:
The filtered view of a site's stealable waiting jobs that the owner site pushes (snapshot on reconnect, deltas, and heartbeats) to one allowlisted peer; it expires as stale if the owner stops pushing.
Entries carry display names (`project` as canonical forge URL + full project path, `job_name`, optional `branch`) and resource specs, never local worktree paths, owner labels, tokens, or hostnames.

**Site**:
One owner's mgr with its hosts. A friend's mgr is a peer site.
_Avoid_: Cluster, region (except when referring to a cloud region)

**Spill order**:
The configurable order of destinations for a waiting job (default: local hosts, then stealing by peer sites, then elastic hosts).

**Steal claim**:
A site's request to take one entry from a peer queue. The owner site grants at most one claim per entry.

**Steal placeholder**:
The local host ledger item that reserves capacity for a steal before the claim and tracks its stages until the stolen attempt ends (after confirmed cleanup) or the steal is released.
_Avoid_: Borrower, lent job (these are the tests-pool lending terms)

**Manager credential**:
A private file-backed secret the coordinator checks for cross-worktree cancel, pause and resume,
and for scoped bulk cancellation. It is not a worktree identity.

**Foreground lease**:
A lease owned and renewed by a `wrq run` client. Its identity is durable, but renewals are
kept in memory. Its window is the larger of the service's grace and the client's declared minimum.
After a restart every live foreground job gets a fresh window. If the client does not reconnect
before it expires, the coordinator cancels the job with a note. A `wrq wait` client never
owns or renews this lease.

**Placement lease**:
A durable, renewable grant from the coordinator to a capable runner for one attempt.
The coordinator records the last issued deadline before sending; the runner holds its
own deadline and cannot start or report execution once it expires. The coordinator
uses the reported deadline to fence execution reports and the last issued deadline to
time **Placement take-back**. Distinct from the client-owned **Foreground lease**.

**Rerun on loss**:
A saved declaration (`rerun_on_loss = true`) allowing a job to run again with a new
attempt identity after fenced placement loss. Absence does not give consent. The
opt-in alone does not make a placement eligible for a fence.

**Fenced successor**:
A new attempt of the same job created by opted-in **Placement take-back**. It waits
for a host that supports fenced successors and cannot use legacy start.

**Placement preparation**:
The runner resolves Compose and creates an attempt's containers without starting them.
It records completion with the attempt identity. The Docker preparation bounds apply;
no **Placement lease** or attempt run time is consumed. An unlaunched preparation expires
independently of the execution lease.

**Launch authorization**:
A request to start an already prepared attempt on its selected runner instance. The
coordinator sends it only after recording the first **Placement lease**. A repeated
authorization names the same attempt and deadline and cannot start containers twice.

**Settlement grant**:
A separate, non-renewable report window recorded by the runner when it verifies a
stop and seals a live **Placement lease**. The grant protects stopped containers
from expiry removal while the runner saves the outcome. It permits only a cleaned
terminal report and never authorizes execution.

**Placement take-back**:
The transition after the last issued **Placement lease** and the post-expiry grace,
or after an unlaunched **Placement preparation** expires. It ends `error: host lost`
by default. With **Rerun on loss**, the job instead returns to its original queue entry
as a **Fenced successor**, up to the loss limit. The old reservation stays held until
the owning runner proves cleanup. See the
[placement lease model](models/placement-lease/placement-lease.qnt).

**Placement expiry enforcer**:
The host-local service that enforces a **Placement lease** even when the pool runner
is down. It records stop proof only when the local engine confirms the attempt's
containers no longer exist.

**Engine log file**:
The disposable record of one job service's output kept by the container engine, distinct from
wrq's retained attempt log that clients replay after teardown.

**Engine log reserve**:
The sum of the per-service **Engine log file** caps charged to the host memory reserve for admitted
jobs until their attempts are cleaned up. It is a ceiling, not the measured size of the files.

**Log cursor**:
The durable sequence of the last output record or omitted interval a client acknowledged.
Reconnection continues after it; when `wrq wait` replays retained output it starts at zero.

**Replay cursor**:
The next output record sequence to read and the UTF-8 byte offset within that record. Unlike a
**Log cursor**, which acknowledges the last complete record or omitted interval, it can resume
inside a record split across bounded HTTP replay chunks.

**Private replay backend**:
The coordinator's opt-in listener for generated HTTP replay, version, capabilities and queue-status
reads. It shares replay slots and state with the legacy listener. Public TLS routing is configured separately.

**Build-to-attempt feed**:
An opt-in view of a job's retained output: the job-level build records first, marked `build:`,
then the attempt log. Both transports use the same sequence space; HTTP uses a **Replay cursor**
and exec wait uses a **Log cursor**.

**Log window**:
A bounded slice of retained output records served over HTTP. Its indexes start at zero and
include omission markers; they may move when retention removes output. They are distinct from
the durable sequences acknowledged by a log cursor.

**Outcome**:
How an attempt ended. For a container job: passed, failed (with its exit code), oom, timeout,
cancelled or error (a wrq or host fault; a job whose containers a runner stop took ends `error: interrupted by a runner stop`, one whose containers a host restart took, with no stop marker, ends `error: interrupted by a host restart`).
For TLA: passed means the configuration's expected result was met; unexpected means the checker
completed with a different result, including a different property violation.

**Preparation refusal**:
A runner's durable record that an attempt ended with a named Docker preparation timeout before any container could launch. A lost start reply does not erase it: the pool recovers the refusal by attempt id instead of starting the job again.

**Kernel OOM evidence**:
A positive per-container cgroup v2 `oom_kill` counter retained in the attempt directory before
the runtime removes the cgroup. Best-effort Linux observation supplements Docker's `OOMKilled`
flag; an exit code alone is not this evidence.

**Runner stop**:
SIGTERM of the combined service (a `docker stop`, a unit stop, a host shutdown). The service stops
placing work, waits at most 100 seconds for its in-flight calls, records on each running attempt
that the runner stopped (a durable marker), saves the ledger and exits 0. The jobs' containers are
siblings and keep running. At the next start a marked attempt whose containers survived is adopted
and its marker cleared; one whose containers are gone ends `error: interrupted by a runner stop`
(exit code 70, logs kept), or paused with that reason when it is a model check with a complete
checkpoint. An attempt without the marker whose containers are gone ends `error: interrupted by a host restart` (exit code 70), or paused when it is a model check with a complete checkpoint.
_Avoid_: Shutdown, drain (as the name of the outcome)

**Recovering**:
The state of the service from its start until it has reconciled every running job with Docker (adopting the containers that survived by label, settling the rest). It answers meanwhile: responses carry `recovering` with the number of jobs it checks, `wrq status` and `ls` report the number checked so far on stderr and list the ledger's jobs, the page shows a notice, and no job is admitted. The host config's `recovery_parallelism` bounds the number of running attempts checked at once. It is not an error.
_Avoid_: Starting, warming up, degraded

**Runner launcher**:
The image's `wrq serve` process that selects a compatible executable in the state volume before
reading the host config or ledger. It supervises that process, forwards signals and returns its exit
status; without a usable volume version it starts and watches the image's own service. Its startup
watchdog gives up a start that stalls or reaches the overall cap. Replacing a predecessor that
cannot write a handover record requires a unit restart; supervised live switches are.
For a plain volume start, the launcher counts consecutive exits before readiness within 90 seconds.
On the third it selects an older compatible version from the last two **known-good runner versions**
(volume versions observed ready for five minutes), or keeps the current choice and reports why.
The launcher
reads the on-disk ledger schema without taking the coordinator's process lock, and skips a version
whose manifest names an older schema without marking it bad. `wrq version --runner --all` lists the
volume versions and their status. The launcher logs the version it starts and passes it to the
child as `WRQ_LAUNCHER_VERSION`. A live switch does not change that initial selection.
_Avoid_: Entrypoint (when naming this supervising role)

**Known-good build pin**:
An entry in the runner launcher's startup history that keeps an observed healthy volume build out of
build pruning. The launcher can enroll only a binary that reports support for these pins, and keeps
at most two distinct builds. A legacy binary is not enrolled for known-good fallback, and ordinary
startup skips it when pins exist or their history is unreadable.

**Runner handover record**:
The versioned `handover.json` a supervised runner publishes before a live `exec`. It names the
source and target and binds the launcher start token and child PID to one handover ID. Startup
reports echo that ID, so an earlier start in the same process cannot satisfy the new watch.

**Startup step**:
The runner's current stage on the way to readiness, with the time it began and a completed count
where known. `service up` means recovery has finished and the runner may admit work. Deferred image recording reports its current inspection batch separately.

**Runner version fetch credential**:
A dedicated repository-scoped read-only Git token the operator mounts in the runner. The local
host config names its file; only the isolated HTTPS fetch uses it, not the build job.

**Runner version candidate**:
The binary, built UI and manifest collected from a passed runner version build job, kept beside
`versions/` until publication. It is not eligible for a version switch.

**Staged runner version**:
A complete runner version published in `versions/` but excluded from both startup and reload
until explicit apply. Its history says `never applied` when published.

**Runner update check**:
A read of the configured update source — either a Forgejo branch and its named gate status context,
or GitHub Releases (`source = "github-release"`, reading `releases/latest` and its tag commit). It
compares the target commit with the running version's recorded commit, reports missing Forgejo gate
evidence as unknown, and builds nothing. A version without a recorded commit cannot establish
whether the target is newer.

**Main gate publisher**:
The Forgejo Actions workflow that runs the gate on the pushed `main` commit through wrq and
publishes `gate/main` for that exact commit.

**Runner update hold**:
A durable operator control that skips scheduled runner update checks until explicitly released.
It survives a restart and does not stop a check already in flight, block manual requests, or hold
Job admission. Distinct from a **Hold** or **Queue hold**.

**Quiet moment**:
A point when no Job is mid-start or mid-admission and no image build or prune apply is in flight.
Automatic runner updates use the normal apply path only at such a point, and wait for running or
stopping Forgejo one-jobs to finish. Other running Jobs do not prevent an apply.

**Runner update ledger backup**:
A consistent SQLite copy taken before an explicit apply or rollback. The state volume keeps the
latest three under `ledger-backups/`, named for the version being switched from. It is for operator
recovery, not automatic restoration after a failed health check.

**Pre-schema ledger backup**:
A standalone SQLite snapshot taken by the runner launcher before a schema-raising start. The
state volume keeps the latest three in `backup-pre-schema-<n>/`. Unlike a **Runner update ledger
backup**, it is tied to the on-disk schema comparison, not an operator's apply or rollback request.

**Working ledger**:
A private SQLite copy for a cooperative schema-raising launcher start. It is separate from the
**Pre-schema ledger backup**. The launcher discards the working ledger on give-up, or atomically
publishes it at `state.sqlite` after authenticated publication readiness and an exclusive check of
the original. HTTP and the coordinator socket remain passive until the service closes the working ledger, the launcher confirms publication, and the service reopens the published ledger.

**Runner update intent**:
A durable record of an apply switch, its predecessor and the admitted Jobs the target must
recover. The target's failed marker records a terminal failure before SQLite history is updated,
so a subsequent start cannot treat the same switch as healthy.

**Runner update rollback**:
A return to the version the running version replaced, requested with `wrq update rollback` or
triggered by an apply health failure. History records the reason. Rollback does not restore a
ledger backup and refuses a predecessor that cannot read the committed ledger schema. Manual
rollback requires a launcher that can settle its separate intent and excludes the source only after
the predecessor reports readiness.

**Schema-changing runner version**:
A candidate whose manifest names a different ledger schema from the running version. Apply needs
explicit confirmation; rollback refuses an executable that cannot read the migrated ledger.

**Version switch**:
The runner replacing its own `wrq` with a newer one placed in its state volume at
`versions/<version>/wrq`, without stopping its container or any job. `wrq reload` (or SIGHUP) starts it:
the service stops as for a runner stop, then `exec`s the new binary in the same process, which reconciles
the jobs (it is Recovering meanwhile) and takes over the listening socket, so a request made meanwhile waits and is answered.
Versions compare by the numbers in their names. A version is checked against its `manifest.toml`
(protocol, ledger schema) before the switch and refused if it fails; one that does not start or misses a readiness deadline is given up.
An early switch error can `exec` the predecessor back; the updated launcher kills a stalled startup
and selects the next compatible version.
The volume keeps the newest three. `just runner-deploy` (the **deploy**) builds a checkout, places it in the
volume as a version with its manifest and page, and calls `wrq reload`. Before publishing, the deploy
prints the schema and load comparison and refuses a high-load schema increase or an unverified
cooperative handover unless forced. Its final verdict distinguishes readiness, give-up, and continuing
startup. `wrq version --runner` and the page's header say which version runs.
_Avoid_: Upgrade, restart (a switch does not stop the container)

**Step**:
A named part of a job reported in its output with the `[step <depth> <name>: started]` marker,
then `passed in <N>s` or `failed (exit <N>) in <N>s`. Depth records nesting.

**CI run**:
A historical direct-script `just ci <recipe>` execution on a Docker host, identified by its Compose
project and `wrq.ci.run` label. Gate, test and clippy now run as submitted wrq jobs; the direct script route is retired.

**CI profile**:
The CPU count and memory limit selected for a Forgejo CI job from its runs-on labels and the host's defaults.

**CI slot**:
A historical limit on concurrent direct-script CI runs from this Mac's repository checkouts,
set by `WRQ_CI_SLOTS`. The direct route is retired; wrq's ledger admits CI jobs instead.

**Fake Docker**:
The `docker` program of the tests (`crates/wrq-fake-docker`). It answers the command lines wrq runs from the containers, networks, volumes and images it keeps in a directory the test owns, refuses and records a call it does not model, and fails the test that leaves an object behind. A test of the gate never reaches a real Docker.
_Avoid_: mock Docker, stub, Docker simulator

**e2e set**:
The few tests that need a real container engine (a kernel memory kill, the real Quint and TLC, Compose's own config, a one-job that reaches the daemon, the shipped Compose example, wrq's own `clippy` job): a module whose name starts with `e2e`, in a file whose name has `e2e` in it. No gate or `just ci test` runs them; the operator runs them with `just e2e` against the machine's own container engine.
_Avoid_: integration tests, Docker tests

**CI cleanup owner**:
A daemon-side container started before a CI run builds or starts its recipe
container. It outlives the Mac client and removes only that run's labelled
resources after completion or an interrupted launch. Normal cleanup removes it last.

**Job file**:
The file in a project's repository, `.wrq.toml` by default, that lists the project's named jobs and what each declares: its kind, CPUs, memory, timeout, volumes and outputs. Agents run a job by its name.
_Avoid_: Manifest, recipe, config

**Sidecar**:
A service a container job starts besides its own, such as a database. It shares the job's quota and declares nothing; a CPU or memory it does declare is a cap inside the quota, never an addition to it.
_Avoid_: Helper, dependency

**Privileged service**:
A started Compose service with `privileged: true`. Its job-file table must declare
`privileged = true`, and its host must allow privileged jobs. wrq still sets CPU
pinning and CPU/memory limits, but the container can step outside both limits.

**Job tree**:
The project's working tree as the client ships it to the host and the runner unpacks it: the build context of a container job. A job's compose file is named by its path from the tree's root, and no service may bind-mount it.
_Avoid_: Workspace, checkout

**Source archive receipt**:
The pair of SHA-256 digests recorded on an uploaded container job: `archive_sha256` (`sha256:<64-hex>` of the compressed `.tar.gz` bytes received by the coordinator) and `source_tree_sha256` (`sha256:<64-hex>` of the canonical sorted manifest covering every regular file's Git mode and content hash and every symlink's target hash). Returned in `wrq submit --json`, `wrq status --json`, `wrq ls --json`, and job API records, and enforceable fail-closed via `--expect-source-sha256`.

**Image build**:
A host operation keyed by the resolved build context, Dockerfile and build arguments. Requests for one key on the same runner share its result and separate build log. A prepared Compose build uses `localhost/wrq-build/<instance>:<key>`, so separate runners on one engine build independently. It has its own CPU quota and memory limit but no time cap; losing a requester does not stop it.

**Runner image smoke check**:
An opt-in queued build of the runner image from a committed tree and a check of its release
binary, UI assets and manifest. It produces a verdict, not a deployable tag or a runner switch.

**Image build generation**:
One execution of an **Image build** on a runner. An isolated canary can give it an owned cgroup
in a transient build slice. An operator stop confirms an accepted kill request, the helper's
empty-cgroup check, and terminal engine rejection of that generation. A key can name a new generation later.

**Prepared image claim**:
A runner's durable record binding an attempt and its Compose build keys to inspected image ids.
A **Claim token** identifies one readiness reply. A Ready claim can be handed to a start;
a Starting claim still protects the images if the runner stops during creation. Released claims
no longer protect images. Neither a claim's age nor a missing container settles a Starting claim.

**Image teardown grace**:
The delay after job resource cleanup before the runner tries to remove the job's claimed
prepared images. It defaults to two minutes; the periodic sweep remains independent.

**Declared base image**:
A named Dockerfile from a job file's `[images]` table. Its version comes from the Dockerfile and its literal local inputs. The selected host builds it on demand before admission, and the main service uses that version.

**Base image alias**:
The `localhost/<name>:current` tag that follows newly built versions of a declared base image
on a host. A Forgejo workflow can name it before any step runs. The alias moves only when
absent or already owned by the submitting project.

**Image use**:
A runner-local record of an immutable image ID observed as a job's base or as its build output.
It holds the reference, source project, job, attempt or prepared build scope, and first and last
observation times. Only a build-scoped receipt records an output; a base observation samples the
local reference before launch.

**Image-use coverage**:
The combined runner's record of which times may include image use it cannot account for.
A restart puts all earlier time on the unknown side of the cutoff, including time spent on a
fallback version. An unresolved image-use scope remains unknown until the operation is known
no longer to consume images. Unlike an **Image use** observation, coverage is about gaps in time.

**Compose image receipt**:
Evidence of the immutable image IDs and use times of a complete owned container roster at
Compose create or launch. A create receipt alone does not show launch use. Unlike an advisory
**Image use** observation, a receipt does not sample a tag.

**Image retention inputs**:
Positive facts for a sweep: the latest sampled base use per image ID and receipt-backed IDs
for jobs confirmed finally ended. Missing observations or local attempt records do not prove
that removal is safe.

**Image sweep**:
The runner's independent cleanup pass for unused managed dangling images and old job images.
Runner-scoped prepared images have their own age floor and are claimed again before create.
The sweep keeps images by recorded identity, not by inherited labels, and retires obsolete
single-tag runner versions while protecting the versions kept by policy or needed for launch or rollback.

**Host image report**:
The last image sweep's inventory after confirmed removals: distinct image IDs, the count labelled
`wrq.managed=true`, the count without repository tags, estimated size including shared layers,
confirmed removals and keep reasons. `wrq status`, `wrq version --runner` and the Hosts page
reuse it. An image count strictly above `image_count_warn` warns without affecting admission.

**Job image cleanup preview**:
A read-only report of the image sweep's eligible candidates: count, estimated size, newest and
oldest, and counts kept by reason. It changes no images or sweep reservations.

**Job image cleanup apply**:
A one-time sweep on one runner's engine, under a held, drained queue. The operator acknowledges
engine quiescence, including no foreign live claims, unresolved reservations or engine writers.
The runner fences its own alias publication and claims and re-inspects each batch before deletion.

**Image sweep reservation**:
A durable marker for one image ID written before the sweep issues its delete. A successful reply
clears it. Without that reply it blocks new prepared-image claims and sweep retries for that ID
until the operator confirms the engine is no longer processing the delete. A prospective reservation
naming the queue also blocks opaque intake in the combined service until settlement. An **image
intake epoch** identifies the queue view before an intake; an earlier view cannot reserve a deletion.

**Image prune fence**:
An engine-local, durable record of the exact versions and epoch in one prune batch. It ends
when the coordinator acknowledges the runner's terminal report, or on operator clearance after
engine quiescence. A lost report leaves it ambiguous. On a single host, opaque intake reserves
the engine and is deferred during the fence.

**Pool intake reservation epoch**:
A unique identity bound to one runner instance and attempt on an engine. Closing the epoch
refuses delayed reservations, image checks and starts; it does not release the live reservation
until the runner confirms that accepted work is settled or never started.
A runner first makes an inert binding for the epoch on its engine. The coordinator can then
journal the host before asking it to reserve; a replacement engine without that binding cannot
acknowledge release of an unanswered reservation. **Intake clearance** records an operator's
release of one ambiguous intake reservation after verified engine quiescence; it retains the
closed epoch so delayed work cannot reopen it.

**Job quota**:
The `cpus`, `memory` and `timeout` a container job declares once. All its containers, the main service and every sidecar, share it. The job's memory quota includes any [Tmpfs reservation](#tmpfs-reservation) on top of declared memory. With the **CPU quota helper**, the containers also share a kernel CPU quota and, if the helper verifies `memory.max`, a kernel memory cap equal to the job's admitted memory. Without it, tests-pool limits apply per container (see **Tests pool**). The kernel holds each container at the memory; the runner adds the containers' memory up and ends the job out of memory when the sum passes it, naming each container's measured use and the largest service. With admission by history on, a job in the tests pool or lent pool normally counts at its **Counted use**, with the quota as its ceiling. A job with tmpfs keeps its full combined memory quota counted.
A sidecar's CPU or memory cap may equal or be below the corresponding part of the job quota; a larger cap is refused.
_Avoid_: Budget, sum of the services

**CPU quota helper**:
The opt-in host service that creates a verified CPU quota slice before an attempt starts and retires it after container cleanup. Compose services and Forgejo task containers share that slice without changing their individual limits. On removal the helper signals only verified conmon processes of removed containers in the owned slice. For ordinary attempts a refusal leaves only the slice pending removal, not the Docker cleanup or the grant; the runner retries the slice with bounded backoff.

**Compose override**:
The second compose file wrq runs a container job with. It pins every service to the job's CPU ids (or gives it the pool as its cpuset), sets its CPUs and memory, and labels everything the project creates with the job's id and host (and the wrq labels) so cleanup can find it.
_Avoid_: Overlay, patch

**Compose project name**:
What a container job's compose project is called, and so what its containers, default network, volumes and built images start with: `wrq-<first 8 characters of the job id>`, then `-<n>` for attempt number `n` from 1 on (the second attempt is `-1`). The runner takes it by creating a volume of that name and reading its labels back; the prefix grows by a character while another job has the name. The full id is in the `wrq.job` label; resources are found by label, never by name. Not the `wrq.source` project, which is the submitting repository.
_Avoid_: Job name (that is the name in the job file)

**Unsettled volume-name reservation**:
A hold on reuse of a Docker volume name while a removal request may still run on the daemon.
The durable record keeps the name, owner evidence and reservation time. The time is not an expiry.

**wrq labels**:
The Docker labels on every image, volume, network and container wrq creates, so what is wrq's can be told from another tenant's on a shared Docker host. `wrq.managed=true`; `wrq.component=` one of `ci-image`, `model-check-image` (and legacy `tla-image`, `quint-image`), `runner-image`, `job-base-image` (the images), `ci-run` (the resources of a CI run), `tools` (the tools volume), `job` (the resources of a container job), `ci-task` (the job, service and docker-action containers a Forgejo one-job's runner creates for its task, labelled through the runner's `container.options`; the step container of a `uses: docker://` step has the **CI task owner label** but not the cleanup labels; the volumes the runner makes for them cannot carry labels), `test` (a test fixture), `runner` (the runner's container and its state and config volumes, which `just runner up` creates); `wrq.created=` the creation time, UTC, in Unix milliseconds (the runner has always stamped it so, and its sweep parses it); and, on a pinned image, `wrq.pin=` its tag (the part after the colon). Labels that say more stay beside them: `wrq.ci.run`, `wrq.job`, `wrq.host` (also on the runner's container and image), `wrq.kind`, `wrq.name` and `wrq.source` (a job's containers only: its kind, its name in the job file and its project name), `wrq.runner` (on a job's resources, the instance id of the runner that created them; an image build has `wrq.image.runner`), `wrq.persistent`, `wrq.source.*`, `wrq.model-check.build`. A `ci-task` container also carries its known `wrq.source.repo_id`, `wrq.source.project`, `wrq.source.workflow`, `wrq.source.commit`, `wrq.source.run` and `wrq.name` at start; these do not replace its cleanup labels. The shared `cargo-registry` and `sccache` volumes belong to other tenants too and carry none of them.
The version behind a base image alias carries `wrq.alias.project`, the repository identity
allowed to move it. The engine's persistent alias publisher volume carries `wrq.alias.runner`,
the runner instance allowed to publish aliases.
_Avoid_: Tag (that is the image tag), annotation

**Generic job image**:
The one image every CI job runs in, for wrq's own jobs and every project's: a pinned Debian base, system packages, mise, one pinned Node LTS for the checkout action and the install script, and no project tool. wrq builds it (`just ci image`) under a tag computed from its files and moves the alias `wrq-job:current` to it; workflows and the host config name that alias. `just ci pins` checks the content pin and alias. `linux/amd64` only.
_Avoid_: CI image (the name of the retired `wrq-ci` image, which held wrq's tools; `ci-image` stays as the `wrq.component` value of the image), base image

**Selected job image**:
The generic job image named by `localhost/wrq-job:selected`. Promotion and rollback set it before moving `current`; the runner uses it to restore a missing `current`.

**Tools volume**:
The Docker volume `wrq-tools` of a host, mounted at `/opt/wrq/tools` into CI job containers. It holds each project's installed tools, mise state and per-namespace install lock in a **Tools namespace**, plus shared downloads and any legacy data. The whole volume is shared read-write, created and labelled `wrq.persistent=true` by wrq and removed only by the owner. Defined once in `wrq-core`; a Forgejo one-job gets it through `container.options` and a `wrq run` job that declares `tools = true` through its compose override. Not the shared `cargo-registry` and `sccache` volumes, which are other tenants'.
_Avoid_: Cache volume, tool cache

**Install script**:
`wrq-tools-install`, shipped in the generic job image and called inside `wrq-tools-exec` from the directory of the project's `mise.toml` and `mise.lock`. It validates the selected **Tools namespace**, verifies its completion records and installs into it under that namespace's `flock` with bounded lock-wait and install timeouts. It counts a version installed only when mise finds it complete.

**Tools namespace**:
One project's mise state, Rust homes and completion records under `/opt/wrq/tools/projects/<project>`, selected by `WRQ_TOOLS_PROJECT`. Unset selects `default`, a shared compatibility namespace. The older root layout and shared download directories stay in place. This is a convention for trusted jobs, not a security boundary.

**`wrq-tools-exec`**:
The generic job image command that validates and exports the tools namespace, then replaces itself with the tool-using command. Each independent entry uses it; an installer child cannot set its parent's environment.
_Avoid_: Bootstrap, setup script

**Job environment**:
The string variables a container job declares for Compose interpolation. They apply only to
that job's Compose calls and are saved in its attempt; Compose decides what enters a container.

**Instance id**:
A runner's random identity, made at its first start and kept in its state directory. The runner puts it on every resource it creates as `wrq.runner`, and its sweep and its job cleanup remove only resources whose own inspected labels carry it, so two runners on one Docker host never remove each other's and nothing without a wrq label is touched.
_Avoid_: Runner name

**Start number**:
The number a runner gives each start it accepts, from a counter that only grows and is kept with the accepted record in the runner's root, so it survives a missing attempt directory. It orders starts without comparing the clocks of two hosts.
_Avoid_: Sequence id, timestamp

**Coverage**:
The runner instance id and highest start number of a `runner-retain` reply. The coordinator echoes the last one it received from a host with that host's next snapshot; a start numbered within it was accepted before the snapshot was composed, so an unlisted one is unknown, while a higher one may be newer than the snapshot and is kept.
_Avoid_: Watermark, high-water mark

**Claim issuance coverage**:
The runner instance id and highest prepared image claim number issued at a `runner-retain` reply. An echoed value bounds reconciliation to Ready claims issued by that runner within the covered range; exact retained tokens and all Starting claims are kept. Separate from accepted-start **Coverage**.

**Slot**:
A 4-CPU share of a host. Only TLA jobs are measured in slots.
_Avoid_: Lane, worker, core

**Size**:
A TLA job's slot count, with CPUs, memory and a time cap from host config: by default small is 1 slot (4 CPUs), medium 2 (8 CPUs), big 4 (16 CPUs); pve sets big to 3 (12 CPUs). It follows the job's expected duration: seconds to minutes, minutes to a dozen minutes, an hour or more.
_Avoid_: Weight, budget, slot demand

**Reserve**:
CPUs and memory held back on a host for wrq, the container daemon, and the kernel; no job is pinned to them.
_Avoid_: Headroom, overhead

**Container memory cap**:
The host config's `[container] memory_cap`: the limit on declared memory for a container job admitted to the tests pool or lent pool, excluding its tmpfs reservation. A job without tmpfs that declares more is admitted with the cap as its quota, shown as "declared 22 GiB, capped to 8 GiB (container cap)". TLA and Quint jobs, sized by `[sizes]`, are not capped.
_Avoid_: Memory budget

**Exclusive-CPU cap**:
The host config's optional `exclusive_container_memory_cap_mib`, used instead of the **Container memory cap** for a container job admitted to exclusive CPU ids, including borrowed ids. When omitted, it defaults to the container memory cap. It is shown as "declared 96 GiB, capped to 64 GiB (exclusive-CPU cap)".
_Avoid_: Memory budget

<a id="tmpfs-reservation"></a>

**Tmpfs reservation**:
The sum of the explicit tmpfs sizes of the Compose services a container job starts, rounded up to MiB. It is added to the declared memory, not taken out of it. The total serves as the job's memory limit and stays fully counted for admission, including under `admit_by_history.memory`. The pool and exclusive-CPU caps compare declared memory alone. A job with no eligible grant is refused rather than clamped. The **Memory split** is the declared memory and tmpfs reservation shown separately in the queue views.

**Disk cap**:
The host config's `disk_cap` of a size (`[sizes.small] disk_cap = "20GiB"`): the most disk a model check of that size may use for its scratch, recovery copy and emitted model together. The supervisor measures them on its heartbeat and stops the engine at once when the sum reaches the cap: the job is paused with the kind `cap` and the reason `at its disk cap of 20.0 GiB (20.4 GiB reached); checkpoint …` if a complete checkpoint exists, otherwise it ends with an error naming the cap and the size reached. A resume at a bigger size has the bigger cap. A size without the key has no cap. It bounds one running job; the free-space floor keeps new jobs off a full disk.
_Avoid_: Quota, disk budget

**Priority**:
A number on each job, defaulted by kind, that decides which waiting job gets free CPUs first. Tests rank above TLA by default.
_Avoid_: Priority class, tier, weight

**Freeze**:
A control on a running TLA or Quint job: `docker pause` of its containers. Its CPU ids are free at
once in the ledger and its memory stays counted. An unfreeze takes the same CPU ids again, or the
job stays frozen until they are free. Not the same as a paused job, which has ended at a checkpoint.
wrq also freezes jobs itself; see **Overload freeze** and **Load freeze**.
_Avoid_: Suspend, stop

**Hold**:
A control on a queued job: it stays queued, with its position, and admission skips it until it is
released. `status` shows the reason it was held for.
_Avoid_: Block, park

**Queue hold**:
A control on the whole queue, every host at once: no new job is admitted while it is in force. Running,
frozen and paused jobs are untouched, queued jobs keep their order, and a job submitted meanwhile is
queued. It is kept in the coordinator's stored state with the time it was set and an optional reason,
so it survives restarts. A manual hold lasts until `wrq queue release`; a deploy's hold also has
an optional drain limit that releases admission without stopping jobs. Not a hold of one job.
_Avoid_: Pause the queue, drain (a drain is the wait for running jobs to end), freeze

**Queue snapshot**:
The immutable view of jobs and their ledger that the coordinator publishes for list and queue reads.
Its age starts when the coordinator captures it, not when a client fetches it. Admission uses the
live ledger, not the queue snapshot.

**Drain view**:
What `wrq queue status` and the banner of a held queue show of the wait for the running jobs to end:
each running job with how long it has run against its cap, and the most time any has left, within
which the hosts are idle. The cap is the longest a job runs (a container job's declared timeout, a
model check's time cap), and most jobs end sooner. Frozen jobs do not run and are not in it, except a job under an **Overload freeze** or **Load freeze**, which wrq unfreezes itself.
_Avoid_: Countdown, ETA (an ETA is a model check's estimate of its own end)

**Home CPUs**:
The CPUs a host's config lists, explicitly, for one side: TLA jobs (TLA-affined cores) or everything else (general cores). wrq gives the lists no hardware meaning. When enabled and capped, idle TLA CPUs may be lent exclusively to container jobs that cannot join the tests pool, while no TLA or Quint job is queued, including on hold or waiting for memory. An exclusive loan takes all its CPUs from the TLA side. With known topology it takes complete performance cores and honors a required kind without mixing; without trustworthy topology it takes logical TLA CPUs. General CPUs belong to the tests pool and are not lent to TLA or Quint jobs. With `lend_tla_as_pool` on, the **Lent pool** replaces exclusive lending to container jobs.
_Avoid_: Partition, owner, quota

**Split job**:
A running job whose CPU ids are not one run of consecutive ids, because no free run of its size existed when it was admitted. It keeps them until it ends; the Hosts page shows it on several rows with a "split" badge and the whole job on the first.
_Avoid_: Fragmented job

**Tests pool**:
The always-on pool of the host's `[cpus] general` CPUs, shared by container jobs. A job in it holds a **share**, its declared CPUs. Each container gets the pool's CPU IDs as its cpuset and a hard quota of the job's declared CPUs or the container's own lower cap. The **CPU quota helper** adds a shared job quota. TLA and Quint keep exclusive IDs and never borrow pool CPUs. A container job may instead borrow exclusive TLA CPUs when enabled; it is not then a pool member.
With `admit_by_history.cpu` off, admission limits the sum of declared CPUs to the pool's size.
With it on, the pool admits by **Counted use** (or by **Usage profile** when enabled), capped per job at its declared CPUs.
The sum of declared CPUs can then exceed the pool's size, but the job's hard CPU quota still comes from its declaration. Not the **Pool** of hosts.
_Avoid_: Shared cores, general partition

**Lent pool**:
The idle TLA CPUs of a host, shared by container jobs as the tests pool is (its ids as their cpuset, a quota of the declared CPUs), when `lend_tla_as_pool` is on. Container and opted-in CI jobs use the tests pool first and start directly on the lent pool if only it can admit them. Both pools use the same rules with their own load and members. CI lending requires `lend_ci_as_pool` (off by default); turning it off leaves running CI borrowers reclaimable. It has no cap and no condition on queued TLA jobs, because its CPUs come back by **Reclaim**. When it grows, a borrower gains only ids allowed by its required core kind, if any; a job whose core kind policy rules out the idle TLA CPUs never joins it. In a **Pool** of hosts, the switch, ledger, CPU IDs, and borrowers all belong to the selected host; IDs are never lent across hosts. Not the **Pool** of hosts.
_Avoid_: Loan, borrowed partition

**Direct lent start**:
A borrower admitted to the lent pool launches on the reserved lent CPUs, independent of the tests brake. An indeterminate create keeps the launch IDs reserved until a verified host boot change and
fresh cleanup; a conflicting host layout or older ledger reader is refused.

**Reclaim**:
Taking lent TLA CPUs back for a TLA or Quint job that could start or thaw but for them: `docker update --cpuset-cpus` moves every borrower container to the tests pool while it runs, and the TLA job takes its ids; the ids left over stay in the lent pool for new jobs. A new borrower still starting on lent CPUs must settle its start before reclaim can proceed. A borrower is never stopped by reclaim. In a **Pool**, only the selected host's runner moves and confirms its borrowers; a model job placed elsewhere does not wait for that move.
_Avoid_: Preempt, evict

**Reclaim deadline**:
A 60-second reporting threshold from the first selection of a reclaim for a model on a host,
including time waiting for borrower starts. Expiry escalates an unresolved **Reclaim** without
allowing the model to use possibly occupied CPUs. It is not a deadline for a CPU grant.

**Freeze-ready**:
A job whose project explicitly allows wrq to freeze it automatically: `freeze = true` in a container job file or the `freeze-ready` label in a Forgejo CI job's `runs-on`. Jobs are not freeze-ready by default. Both **Overload freeze** and **Load freeze** require this opt-in; it does not bypass their load thresholds.

**Overload freeze**:
wrq's own **Freeze** of container jobs when the tests pool is overloaded, behind `freeze_on_overload`: while the pool's mean live use over 30 s is at least 95% of its CPUs and its running jobs' summed measured demand is over 1.5 times its size, the lowest-priority, most recently started job is frozen, one at a time until the sum is at most 1.5 times. A frozen job leaves the sum and the counted CPUs, its memory stays counted, and no job joins the pool while one is frozen. Jobs are unfrozen in reverse order once the sum with the job back stays at most 1.2 times. Only **Freeze-ready** container jobs other than Forgejo CI can be frozen. Frozen time does not count toward wrq's timeout.
_Avoid_: Suspend, throttle (that is the kernel holding a job to its quota)

**Load freeze**:
With `admit_by_load` on, wrq pauses the newest eligible tests-pool job at or above the avg10 hold threshold while active CPU declarations exceed capacity. It waits for the next **Pool load** reading after confirmation and normally thaws in reverse order on the first fresh avg10 reading at or below the resume threshold, without a burst headroom check. Each automatic freeze holds admissions only into its own pool, until the runner confirms the thaw. Memory stays counted; frozen time is excluded from wrq's timeout. Forgejo CI pauses only its labelled task containers, so one-job still reports. Forgejo's own timeout keeps running; wrq requests thaw at the **CI freeze cap**.
Any **Freeze-ready** member of the tests pool may be picked, newest to join first. Reclaim does not wait for a freeze or count as an overbooked admission.
In a pool, only the owning host's fresh load and runner observations govern the transition. An
unanswered control keeps the hold and blocks further normal actions on that host. A runner-side
control revision prevents delayed requests from undoing a newer control.

**CI freeze cap**:
The cumulative **Load freeze** time per Forgejo CI attempt at which wrq requests thaw, set by the owning forge's `[forges.<name>].freeze_cap_secs` (default 120 seconds).

**Sample**:
An interval's mean and maximum CPU and memory use, cgroup `memory.peak` when available, and throttled counter, with the job, host and service it belongs to, kept in the **Metric store** every 10 s. The independent sampler reads cgroups once a second, apart from the **Poll round**. A final sample covers the partial interval before exit, since a cgroup is gone once its container exits; older samples cover 5 s. A sample can also name the container's tests or lent pool at sampling time. Exclusive, unknown and older samples without a pool still count towards host totals.
_Avoid_: Tick, datapoint

**State volume size**:
Logical file bytes by kind in one host's state volume: database, backups, attempts, archives and
samples. A partial kind counts only the files visited. Unknown means there is no figure, not zero.

**Metric store**:
The store of every host's samples and wrq's own metrics, on the coordinator: a SQLite file separate from the coordinator's store, with OpenTelemetry metric and attribute names, behind the `SampleStore` interface so another database can replace it. Raw samples live 14 days and 1-minute rollups a year, set in the coordinator host's config.
_Avoid_: Telemetry DB, history (that is the **Run history**)

**Runner usage minute**:
The coordinator process's CPU time over a minute, with the running build and point readings of
resident memory, threads, open TCP connections and queue counts. In the **Metric store**, thread
rows assign the same CPU time to Linux thread names and to `exited`, the remainder the sampler
could not assign to a name. These figures exclude child processes. Hourly rollups keep CPU totals
and gauge peaks by build. HTTP route costs measured in the minute use the same route templates
and status classes as the **HTTP route cost report**, with interval counts instead of lifetime totals.

**Run figures**:
What an attempt's samples come to when it ends: its CPU mean, median, p90 and peak, its memory peak, and its throttled and frozen time. Memory peak is the sum, over its containers, of each one's highest `memory.peak` (or highest sampled memory use when unavailable), at least the highest sampled aggregate, so a job with a sidecar is counted whole. Kept per attempt, so admission never reads raw samples. Distinct from the **Job meter**, which sums a job's use over its attempts for the Stats page.
_Avoid_: Profile (that is a **CI profile**), stats

**Contended run**:
An attempt whose own tests pool or lent pool met its **Pool load** threshold, or whose containers
met their CPU pressure threshold. Its run figures record the fraction of attempt time covered by
either condition, counting overlapping intervals once. With neither reading the share is unknown,
not zero. Host-wide pressure and time throttled at a CPU quota are separate. Load-aware admission
uses clean attempts to estimate **Expected CPU use**.

**Usage profile**:
A job name's typical CPU over time since start: ten-second steps, each a configured percentile of recent eligible attempts' mean CPU use, capped at the declared CPUs. Attempt profiles are stored at settlement for up to six hours. The job detail API shows coverage and, for a running job, its position and expected CPU ahead. With `admit_by_history.cpu_profile` on, pool admission checks the profiles of running jobs from their elapsed times and the newcomer from zero over the configured horizon, rather than one CPU figure.

**Measured demand**:
The history part of what admission counts a job in the tests pool or the lent pool at: from the run figures of its last 10 attempts that ended `passed`, `failed` or `oom`, under the same project and job name (CI: repo, workflow and job; never the branch), the median of their p90 CPU and the largest memory peak plus 10%, each at most the job's quota. With fewer than 3 such attempts it is the quota.
_Avoid_: Estimate (that is a model check's time left), forecast

**Counted use**:
What admission counts a job in the tests pool or the lent pool at: a waiting job at its **Measured demand**, a running one at the larger of that and its live use (the highest reading of the last 30 s), capped at its CPU declaration and memory quota. Admission counts a job with a [Tmpfs reservation](#tmpfs-reservation) at its full memory quota instead.
_Avoid_: Load (that is **Host load**), usage

**Overrun margin**:
Memory that admission into a pool keeps free besides the counted use: the largest gap between a job's memory quota and its counted memory, among the running jobs and the job being admitted, so any one job can grow to its own limit without the host running out.
_Avoid_: Headroom, buffer

**Overcommit ratio**:
The declared CPUs of a pool's admitted jobs over its size (the tests pool or the lent pool), recorded in the metric store. Over 1 means the admitted declarations exceed the pool size.

**CI container control**:
The forge-neutral interface through which wrq handles every CI container, whichever forge's runner made it: find it by its wrq labels, change its cpuset and quota, freeze it and sample it. Forgejo's one-job plugs into it; GitLab and GitHub runners are to plug in later.
_Avoid_: CI adapter, runner shim

**CPU topology**:
The logical CPUs of a host, each with its performance or efficiency kind, kernel core id and
thread sibling ids. On a host without hybrid CPU lists, all CPUs have one kind. This is a
hardware description, not an admission rule.

**Core kind policy**:
A CPU choice may require a core kind, prefer one, or have no kind preference. The pure choice rule
can permit mixing kinds; requiring a kind stays strict. An unrestricted choice with mixing keeps
the logical-CPU choice. With known topology an exclusive TLA loan takes only complete performance cores, so it does not mix. The lent pool respects a required kind; tests-pool shares and TLA and Quint jobs do not use the kind policy.

**Ledger**:
The queue of one host and the rules that decide which waiting job starts: which CPU ids it is pinned to, whether its memory fits, and who goes first. Pure code over a state value, with no Docker.
_Avoid_: Scheduler, allocator

**Admission**:
A waiting job starting on a host: the moment the ledger gives it concrete CPU ids (or a pool share) and counts its memory against the host's usable memory: its memory quota and the running jobs' (a TLA or Quint job always counts so), or, for a job joining the tests pool or the lent pool with `admit_by_history.memory` on, the **Counted use** of every running job and itself plus the **Overrun margin**, with full memory counted for jobs with a [Tmpfs reservation](#tmpfs-reservation). With `admit_by_history.cpu` on, such a job's CPUs are its counted use too, unless the optional **Usage profile** rule is on.
_Avoid_: Dispatch, placement (placement is the coordinator's choice of host)

**Overtake**:
A grant to a job submitted after another job that is still waiting. This compares submission order, not queue position after sorting by priority.

**Aging memory reservation**:
An opt-in per-host admission rule that protects an older job waiting only for memory from later arrivals. Its bounded lifetime starts when it activates, not when the job joins the queue. An expired reservation cannot renew for the same queue entry on that host; nothing interrupts running jobs.

**Host config**:
The file that lists a host's TLA-affined and general CPU ids (every other id is the reserve), its memory and reserve, and the sizes with their CPUs, memory, time cap and `may_borrow`. A reload (`wrq reload`, or SIGHUP of the runner) applies to jobs admitted afterwards and never to a running job, which keeps and shows the CPUs, memory and time cap it was admitted with (a queued job shows the current ones, "if started now"); a file that is refused leaves the running config.
Image deletion uses the accepted host config's image references, not the file on disk or the
startup copy. The runner keeps that view unchanged from engine resolution through removal.
_Avoid_: Settings, budget

**Host**:
A machine, reached through a Docker context, with its own CPUs, memory, platform and wrq runner. The coordinator places each job on a host.
_Avoid_: Node, worker machine

**Client config**:
The one file per machine, `$XDG_CONFIG_HOME/wrq/config.toml` (default `~/.config/wrq/config.toml`), that tells the `wrq` client which Docker context reaches the runner (`context`, default `pve`) and the runner's container name (`runner`, default `wrq-runner`). A setting comes from the first of: the `--context` flag, the environment (`WRQ_CONTEXT`, `WRQ_RUNNER_CONTAINER`), the file, the default; `wrq config show` says which. `wrq config set` writes it and `wrq config check` asks the context's daemon for the runner. The CI scripts read the same one.
_Avoid_: Settings file, profile

**Coordinator**:
The wrq runner, on one designated host, that holds the global queue and decides which host runs each job.
_Avoid_: Scheduler, master, leader

**Pool**:
The set of hosts the queue places jobs across.
_Avoid_: Cluster, fleet

**Elastic group**:
A configured set of cloud hosts the coordinator grows and shrinks.

**Elastic host**:
A host of an elastic group. It is enrolled at runtime and removed only after it drains.
_Avoid_: Node, instance (except when referring to the cloud VM)

**Host enrollment**:
Admitting a host of an elastic group at runtime with a verified enrollment credential (such as a GCE instance identity JWT).

**State split**:
Offline preparation of separate coordinator and runner state from a combined snapshot. The coordinator
keeps the queue, ledger and history; the runner keeps its instance identity and attempt files.

**Placement generation**:
+A positive number the coordinator assigns to a cpuset move for one attempt on its placed runner.
+The runner records the newest generation before moving any containers. An older request or a
+different cpuset for the same generation is refused; a repeat of an applied move needs no Docker call.
+
**Host state**:
Whether a host's runner answers with a responsive container engine: up, silent (once its runner
stops answering, or reports container-engine polling stalled, for the host config's silent time)
or down (silent for its down time). A returning responsive answer makes the host up again. Pure
code over a state value and the time passed in, with no Docker.
_Avoid_: Health, liveness

**Lost contact**:
A running job's state after its host goes silent: the job is kept, not killed, for the host config's
grace period. A coordinator restart keeps this status and gives it a fresh grace starting at
restart. The first tick at or after the grace deadline while the host is silent or down ends the
job `error: host lost` with a hint to resubmit. A runner answer processed before that tick restores
contact even at or after the deadline; the job is settled from what its containers and files show.
At equal timestamps, processing order decides. A reply after expiry does not change the outcome.
wrq never re-runs it.
_Avoid_: Orphaned, zombie

**Host-loss CPU hold**:
A reservation in a pool host's ledger for CPUs and memory that a host-lost attempt may still use.
The job stays ended. Exclusive CPUs stay reserved, lent CPUs become exclusive claims, and an
unresolved tests-pool reservation blocks new placements on that host. The hold survives a
coordinator restart. Only the runner's cleanup proof or an attempt-bound non-start proof (from
a closed intake epoch or model non-start fence) releases it. Ledger schema 7 prevents older
readers from placing onto a host with unresolved shared capacity.

**Model non-start fence**:
A durable refusal of delayed starts for one model attempt on its selected runner instance.
The runner records either acceptance of the start request or closure before acceptance. Exact
proof of closure from the bound runner can release the **Host-loss CPU hold** without cleanup;
an absence report alone cannot. Ledger schema 8 refuses older readers that could ignore the binding.

**Host load**:
The larger of a host's reserved CPU fraction and reserved usable-memory fraction,
measured in thousandths. Placement compares eligible hosts using their current load.

**Pool load**:
The mean busy percentage of the logical CPUs currently in the tests pool or lent pool, over 10 and
60 seconds, and the busiest member's 10-second average. Linux `/proc/stat` counts everything but
idle and iowait as busy. With any member unreadable or either window incomplete, the pool load is
unknown, not zero. It is not **Host load** or **Host pressure**.

**Lent pool load**:
The **Pool load** of only the TLA CPU ids currently available to lend. No lent ids means
unknown load and no admission. With `admit_by_load` on, the lent pool has its own brake and
settling window. Tests is preferred when both pools can admit the job by declaration or both
would overbook, but a lent fit by declaration takes precedence over overbooking tests.

**Host pressure**:
The host-wide CPU stall share from Linux PSI `some`: the percentage of time at least one runnable task waits for CPU, reported over 10 and 60 seconds. An unreadable measurement is unknown, not zero. Distinct from **Host load** and per-job CPU use.

**Brake**:
A per-host admission rule behind `[admit_by_load]`, off by default. At the hold threshold for a pool's 10-second **Pool load**, no new jobs join that pool. The tests brake also prevents exclusive admissions from taking declarations over the host's configured CPUs. In a **Pool** of hosts, the coordinator applies the tests brake independently using each runner's load. Each pool's brake releases at or below the resume threshold only when its 60-second average is below hold (defaults: 90/75% hold/resume). Missing load prevents shared-pool admission under **Actual room**. The brake itself does not pause running jobs; see **Load freeze**.

**Actual room**:
The CPU target of a pool (85% of its CPUs by default) minus busy CPUs and the outstanding
reservations for ramps and staged borrowers. Busy CPUs are the larger of the pool's 10- and
60-second means, with measured use from covered ramps as a floor. Measured use from new starts
and inbound borrowers is added until both windows cover their entry. A measured ramp reserves only
its declaration minus measured use. A pool with no members or uncertain inbound
moves, both fresh busy means zero, and its brake off has its full size as actual room.

**CPU reservation**:
Under load admission, protection for the oldest eligible general-side job after it waits past
`reserve_after_secs`, measured from the durable queue timestamp even before its first image check.
Age ties go to higher priority, then earlier submission. The reserved job goes ahead of jobs
competing for its room. While neither pool fits, later starts in eligible pools must leave
its declared CPUs of **Actual room**. If a pool fits but the first image check defers the head,
a later job can use the other pool without spending the head's CPU room, memory or log reserve.
The reservation protects the fitting route when there is one. The waiting reason describes the
current blocker: for a room wait it names the best eligible pool's measured room, even if the
retained reservation names another pool. The reservation belongs to the waiting entry, not a
running attempt. A pool that cannot run the head remains available.

**Staged borrower**:
A lent-pool job that may be on tests CPUs while its placement is unconfirmed. In tests-pool
**Actual room** it counts at measured use plus any remaining **Ramp** reservation, or at its
**Burst reservation** while unmeasured.

**Overbooking**:
Admission to the tests pool or lent pool above its size by declared CPUs. The chosen pool's two
**Pool load** averages must be below `admit_below_load_pct` and its **Brake** must be off. Settled
jobs count only through measured pool load. **Load freeze** relieves tests-pool saturation. Each pool waits for
its own overbooked starts to be confirmed and for `settle_secs`. An earlier overbooked ramp also
holds overbooking until its live use or its peak is observed. Jobs that fit by declaration do not
wait for these conditions. Quotas stay unchanged.

**Historical CPU peak**:
The 90th percentile of clean attempts' p90 CPU, capped at declared CPUs. With too few clean
attempts, the declaration counts. It is used in the conservative burst check, not a cap on
measured CPU use.

**Burst reservation**:
The conservative CPU reservation for an inbound borrower without fresh complete samples:
the greatest of its **Historical CPU peak**, half the declared CPUs and the maximum remaining
step of the clean usage profile, capped at the declaration.

**Start confirmation deadline**:
The time after which an unconfirmed shared CPU grant needs proof from its owning runner, when that runner supports the **Start confirmation fence**. Non-start or cleaned-up completion permits a new attempt; a verified live attempt keeps its grant. Without proof the reservation stays held under the host-loss rules. Distinct from the **Ramp**, which limits how long a grant reserves startup demand.

**Start confirmation fence**:
The owning runner's durable closure of one attempt's permission to launch. The runner can close and report a specific attempt without stopping it if it is already running. Closure survives runner restart and does not apply to a new attempt number.

**Ramp**:
A tests-pool or lent-pool job's startup demand under load-aware admission. For the first `warmup_secs` (default 60; 0 disables it) after start, the job counts at its declared CPUs rather than actual CPU use so concurrent starts do not overbook a pool before jobs ramp up. The ramp check looks
at the peak of the remaining clean **Usage profile**, indexed by attempt age when known. The
ledger's grant is a fallback origin and sets the hard cap at grant time plus `ramp_max_secs`
(default 300). A missing or late receipt cannot extend that cap. The peak is capped at the
declaration, which also counts for missing data.
The ramp ends at the cap or after two steps at or below the full profile's later-half median,
whichever comes first. Those steps count only after the last above-median step before the cap
or, if none exceeds the median before the cap, from the first step that reaches it. A confirmed ramp can end earlier when a complete 60-second
live window across all running containers and the remaining startup profile both peak at or below
a quarter of the declaration. The remaining startup profile must cover at least the next 60 seconds before the exact cap.

**Expected CPU use**:
The median of the CPU medians from the newest eligible attempts with known contention below `contention_max_share`, bounded by the job's declared CPUs. If there are too few clean attempts the declaration counts instead. This is separate from **Counted use** and does not replace a newcomer's declared CPUs in the **Actual room** check.

**Volume margin**:
The maximum extra host load allowed when preferring a host that holds all of a
container job's declared persistent volumes. It uses the same thousandths as host load.

**Platform contract**:
A container job's supported `platforms` list. The submitter promises compatibility
of its source builds, base images and sidecars; placement does not inspect registries.

**Model**:
A [TLA+](https://lamport.azurewebsites.net/tla/tla.html) or [Quint](https://quint-lang.org/) specification, checked as a job.
_Avoid_: Spec (when it means the job's input rather than the design document)

**Content id**:
The SHA-256 identity of a model-checking job's module name, packaged file hashes, checking
options, expected result and engine identity. Quint also includes its compiler and Apalache
identities. It is independent of the submitting source and size.

**Engine identity**:
The model checker's name and version: the tlx revision or the TLC jars' version.
Different identities never share cached results.

**Automatic symmetry (`autosymmetry`)**:
tlx's detection of interchangeable model values and reduction of equivalent states. On by default
for TLA jobs; a configuration can override its job's setting. It does not change the content id.

**Job reference**:
A source and declared job name associated with a TLA content id. Reusing identical inputs adds
the new source's reference, so the job remains visible in each submitting worktree's scope.

**Original selection**:
The submitting worktree, declaration name, selected model configuration or tests, and declared options
of the submission that supplied a job's inputs. A later **Job reference** does not replace it.

**Checkpoint**:
A complete model-checker snapshot kept on the host that ran the TLA job. A resume copies it into
a fresh attempt; failed recovery never changes the kept snapshot. Its storage outlives attempt logs.
For tlx, the supervisor first preserves each observed committed checkpoint as a verified, synced copy
within the attempt, so the engine's layout restart cannot remove the retained files.

**Workers**:
The threads a model checker runs, its `-workers` option; the word means nothing else here. tlx runs
one per CPU its job holds, at every attempt. TLC recovers a checkpoint only with the count that wrote
it (more are refused, fewer miscount), so a resumed TLC job holds that many CPUs whatever its size.
The page and `wrq status` show them as "workers 4 of 12 CPUs".

**Pause kind**:
Why a job is paused, which decides what it waits for: `requested` (a **manual pause**, by `wrq tla pause` or the page: it waits for the owner and a resume continues it as it is), `cap` (a **cap stop**: the job reached the running-time cap of its size, a size violation that needs a decision: a longer cap or a bigger size, a bounded model, or cancel), `interrupted` (a runner stop or host restart paused it: the system's act, nobody's decision) and `resume_failed` (a resume stopped before a checkpoint). A run asked to pause that also reaches its cap before the checkpoint takes the kind of the one that came first. A record that holds only the text reads as the kind its text meant. Every kind exits 75.
The page and `wrq status` show them as phases: **Paused** (`requested`, and the system's `interrupted` and `resume_failed` under their own words) waits for the owner; **At its cap** (`cap`) waits for a decision and is the only one the top bar counts ("N need a decision"). `wrq ls --paused` in text lists both; `wrq ls --at-cap` lists only cap stops. In JSON, `--paused` and `--at-cap` select the two separately.
_Avoid_: Pause reason (the reason is the text beside the kind)

**Probe**:
The report of a TLA job's queue at its cap: pending states against distinct states, and queue
growth since the attempt's first progress sample. A queue of at least 40% of distinct states or
growth of at least 10% suggests more time. The probe never changes a job's size.

**Forge name**:
The local name of a forge in `[forges.<name>]` in the host config. It identifies one configuration,
independently of its **Forge kind**. A CI job records the name of the forge that supplied it.
Job detail shows it when known; job lists, Hosts and Stats show it when the CI host has several
configured forges.

**Forge kind**:
The service type that determines which settings a named forge accepts: `forgejo`, `github`,
`gitlab`, and `gitea` all support CI intake and ephemeral runner execution.

**Forge adapter**:
The coordinator interface for polling waiting CI jobs, provisioning and starting a job, reading
its outcome, and cancelling it before or after start. Forgejo, GitHub, GitLab, and Gitea implement it.
This is separate from **CI container control**, which operates on the running containers.

**Actor pre-check**:
Before registering an ephemeral runner, the mgr checks that every waiting task in its matching
scope has a forge-authenticated actor the mgr accepts. The check is on a snapshot; it does not
bind the forge's later assignment. Labels route by capacity, not permission.

**Forgejo handle**:
The opaque identifier for one Forgejo CI job attempt, used to ask `forgejo-runner one-job` to claim
that attempt.

**Forgejo scope**:
Which waiting CI jobs the poll asks for, the host config's `[forgejo] scope`: `repositories` (the listed repositories, one request each, the default) or `instance` (every repository, one request to the admin route; the token is a site administrator's with `read:admin`, and the runner an instance runner). The Forgejo job source's `project` is `repo-<id>` until the repository lookup succeeds or the one-job's early log supplies `owner/name`; the lookup wins when available. The separate `Source.project` is unchanged.
_Avoid_: Mode, level

**Accept list**:
The optional `accept` table on a pool host entry. Each supplied list restricts placement to exact
matches; an absent list adds no restriction. Repository, actor, branch and event lists apply to
forge CI only, and unknown metadata cannot match a configured list. GitHub launch eligibility
requires explicit event, actor and branch matches; on a rerun, both the original actor and the
rerun initiator must match. Labels are not permission.

**Refused run**:
A GitHub run whose forge-supplied metadata does not satisfy the host's accept list and the
same-repository push rule. It remains visible in discovery with a reason but is not eligible
for launch.

**Pool job source**:
The job source kept with a pool's placement inputs: project, branch and repository, plus the forge
identity, repository, actor, event and ref for a CI job. It keeps the original job source on resume
and follows the forge lookup while placement inputs are retained. A polling scope may identify a
repository by id before lookup; an unknown actor stays absent. Submitter labels are not part of it.

**Forge source**:
The CI job record's forge identity and metadata: forge name and kind, repository and run ids,
project, short commit, repository run number, ref, run URL and title. The record still stores it
under `forgejo` for compatibility.

**Forgejo job source**:
The **Forge source** of a Forgejo job. Lookup is asynchronous; failures are retried while the job has not ended. Without repository access, an early one-job log message supplies the project after start; a successful lookup takes precedence. Workflow container labels are set at start and may carry the `repo-<id>` fallback; the record and pages carry the resolved source.

**Forgejo actor**:
The original run trigger's Forgejo login, read from the matching run's `trigger_user`, not the Git
commit author, the workflow payload or the **Job owner label**. A scheduled run or a run without
an established trigger user has an unverified actor. The **Forgejo job source** records the run
event separately, even when the actor is unverified.

**Forgejo claim refusal**:
+A completed exact-handle request that returned no task. The one-job did not own the task;
wrq records a cancellation after cleanup, without reading a task conclusion. A missing task id
or a one-job exit code alone is not a refusal.

**One-job no-task report**:
The complete info-only poller transcript ending in `Error: no task received` and exit 2, with
no evidence of a task of its own. It ends only the wrq job as cancelled. Unlike a confirmed
**Forgejo claim refusal**, it does not prove that no task remains claimed.

**Forgejo task conclusion**:
The Forgejo API's result for the task id named by one-job. After cleanup it decides the wrq
CI Job outcome independently of the one-job process exit, which wrq retains as evidence.

**Forgejo poll**:
One lookup of the waiting CI jobs of the configured scope. The coordinator records each handle it
placed, durably with its job, so a poll or a restart does not start it again. A queued job
withdrawn on a complete omission can requeue at the same id if later listed as waiting; no
admitted or explicitly cancelled job is retried. A recorded handle not seen waiting for ten
minutes is forgotten. On each coordinator restart every recorded handle gets a
fresh ten-minute grace, so a restart can delay forgetting an absent handle; repeated restarts can
extend it again.

**CI job request**:
The container job that runs `forgejo-runner one-job --handle <h>` for one waiting CI job: the
runner image, the profile's CPUs and memory, the CI priority, and a timeout of the CI cap plus the
grace period. The generated one-job config and the shared registration are copied into its
container, which runs as root and uses its **Container API proxy**; its job tree holds only its compose file.

**Container API proxy**:
A per-job Unix socket for Forgejo one-job. It reads the job's current published ledger cpuset inside each Docker-compatible container create and sets it on the request, refusing conflicting placement options. Create and a CPU move share a per-job lock. The socket adds a **CI task owner label** (`wrq.ci.task-owner`) so a move also finds task containers without Forgejo's labels, including `docker://` steps. Other calls stream through to the engine. This is a placement boundary, not a daemon authorization boundary.

**Forgejo reach**:
What the one-job and the containers its runner creates need to reach an instance with a private name and CA, set by the `network`, `extra_hosts` and `ca_file` keys of `[forgejo]`: the network the one-job joins, `--add-host` options, and the CA mounted read-only with the variables that make the runner, Node and git trust it.

**Runner endpoint identity**:
A runner's stable iroh public key. The coordinator binds it to a host in the pool file or at enrollment; the runner proves it on every connection.

**Runner registration**:
The secret that says which Forgejo runner a CI job's one-job is: the `server.connections` YAML the Forgejo
UI gives out (`url`, `uuid`, `token`), or the `.runner` JSON of `forgejo-runner register`. wrq detects the
format; the connections one goes into the generated one-job config with the labels wrq announces
(`<label>:docker://<job_image>`), the other is copied as `/data/.runner` and gets those labels as
`runner.labels` of the config (the runner reads none from the file). A registration's own labels, if it
has some, are kept. `wrq forgejo check` reads it.

**Registration reference**:
A Forgejo table's `registration_secret`: a name, not a path or credential. The executing runner
resolves it in its own secret store without giving the coordinator the **Runner registration**.
In a pool the job can use any eligible host of the settings host's platform unless its one-job
needs a CA file or a non-default Docker socket path from that host.

**Job label**:
The label (`job_label` in `[forgejo]`, `wrq-ci` on pve) a CI job's `runs-on` must carry for wrq to take
it. With none set wrq takes every waiting job of the polled repositories. It lets wrq run beside another
runner until the cutover: only a workflow that asks for the label goes to wrq.

**CI cap**:
The longest a CI task may run, from host config. It is the runner's own `runner.timeout`; the CI
job request's timeout adds the grace period as a backstop.

**Level series**:
The recorded progress samples of a TLA check, including level ranges, running time and resource
use. It continues across explicit checkpoint resumes as one series; level boundaries and sizes are approximate.
Each record carries its resolution: how often the engine prints progress (tlx every 10 s, TLC once a minute, flagged coarse).

**Estimate**:
The time a TLA check has left, a pure function of its level series: the queue divided by how fast it
shrank over a recent window, flagged coarse when that window holds once-a-minute (TLC) progress.
It is withheld, with a message, when the series has too few levels or the queue is still growing.
_Avoid_: Prediction

**Typical duration**:
The median running time of a job name's last 20 recorded attempts, used to estimate when its
resources may be free; fewer than three recorded durations use the job's cap instead. Container
durations are kept for at most 256 names, 20 durations per name, evicting the least recently
recorded name when a new one exceeds the limit.

**Expected start**:
An estimate of when a waiting job's CPU and memory needs can be met, based on running holders'
**Typical duration**. The pure estimate treats CPUs as interchangeable and the job as first in
line; it ignores lending, pool shares and holds. It says these assumptions and why no estimate is
available, and an overdue holder's expected release is now, with its overdue time stated.
_Avoid_: ETA (that is a model check's estimate of its own end)

**History estimate**:
The time a TLA check has left, and its peak memory and disk, from the comparable complete runs of its
configuration in the run history: each such run's curve from the level this run has reached,
scaled by how long this run took to reach it against that run. It is the mean over those runs, with how
far the farthest one is from it and how many runs it rests on, and is flagged coarse when a time it
rests on comes from once-a-minute (TLC) progress. With no comparable complete run it gives no
estimate, and nothing else. It is advice: the size rule does not use it.
_Avoid_: Prediction

**Run comparison**:
A running TLA check set against the earlier runs of its configuration: its running time at the
level it has reached, the time of the newest comparable complete run at the same level with the
difference and its percentage, and the history estimate. `wrq status` and the `wrq:` line show it as
`level 41, 9m12s (prev 7m05s, +30%), est 38m ±6m from 4 runs`; `--json` carries all of it.
_Avoid_: Diff

**Progress**:
Where a job stands, as `wrq status` and `--json` show it: a queued job's position and what it
waits for, a running TLA job's counters and estimate. While queued, `wrq run` and `wait` also
print its position and waiting reason at the start and every 10 seconds by default; while running
they print new output rather than progress lines. The kind's
`render` turns the latter into text, such as `12.4M distinct states, eta 9m`.

**Progress panel**:
The part of a TLA or Quint job's page that shows its progress: the counters, the growth curve of
the level series, the estimate, the size with its cap, and at a pause the probe's verdict. It holds
the run comparison in a marked slot.

**Runner fact**:
A sequenced supervisor report carried in a runner observation. A level, heartbeat, resume or
engine-memory fact keeps its sampling resolution; the coordinator stores an attempt id and
sequence only once on replay.

**Acknowledged sequence**:
The last runner fact sequence of an attempt that the coordinator's Store holds, sent to the
runner in each observation request so the reply carries only newer facts. Merging rows never
lowers it.

**Run history**:
The runs of one TLA or Quint configuration, keyed by project, job name and configuration name and
kept in the coordinator's store. It also serves the choice of a size.

**Run entry**:
One run in the run history: its content id, engine identity, spec and configuration hashes, size,
host, source, times, outcome, whether it is complete or partial, its totals and the time it spent
paused. Its level series is a separate record. A paused run that resumes is one entry, and a cache
hit adds none.

**Comparable run**:
A run in the run history whose spec hash and configuration hash equal the reference's, so its level
series can be set against the reference's. The reference is the hashes a client gives, or the
newest run's. Listing a key's runs flags each as comparable or not.

**History cap**:
The host config's limits on the run history: `keep_runs` newest runs per key and `max_disk` for
all stored entries and series. Retention applies them when a run settles, always keeps a key's
latest complete run and its longest run, and drops series before entries.

**Job meter**:
What a job records of its own use for the Stats page: the CPU-time and memory-time it used, summed
over its attempts, and the spans in which it waited for memory or for CPUs. A job that ran before the
meter was kept has none and is left out of the host totals.
_Avoid_: Usage history, accounting

**Capacity statement**:
In the [shared capacity design](docs/shared-capacity-accounting.md), the executing mgr's signed
record of one peer **Attempt**, its placement, and its measured use and coverage. Unlike local
**Run figures** or the **Job meter**, it is evidence both mgrs can match for that attempt.

**Bilateral capacity balance**:
In the [shared capacity design](docs/shared-capacity-accounting.md), the CPU-time and memory-time
used and given between two authenticated mgrs, with separate net figures over a reporting window.
It is a read-only comparison of reconciled attempts, not a debt or an admission rule.

**Job group**:
The jobs counted in one Stats overview row, within the selected window and filters. Within each
project, TLA and Quint each have their own group, and container jobs group by job name. For Stats,
Forgejo CI uses `<repository name> ci` as the project, or `repo-<id> ci` if no retained job of that
repository has a known name.

**Host totals**:
The Stats page's figures for the whole host over a window: memory and CPU-hours reserved against used,
idle CPU-hours, and the shares of the time a job waited for memory (memory-bound) or for CPUs (CPU-bound).
They ignore the project, kind and outcome filters. Reserved means declared, whatever admission counted.
The sampled figures also break out CPU-hours, memory GiB-hours and throttled time by host and named
pool, with the first included sample time (or rollup minute). Samples without a pool remain in host totals only.
_Avoid_: Utilisation, load

**Exit note**:
The first exit fact recorded for a container: when the runner learned it exited and its exit code,
if known. It can be read without consuming it or taken once; later notes do not replace it.

**Observation**:
An immutable snapshot of a runner's inspected containers, published by a separate thread. Its time
is the completion time of the last successful read; a failed read retains those containers and
marks the snapshot stale. A snapshot before the first successful read is stale too.

**Poll round**:
The polls of all the running jobs of one host that the coordinator's loop starts in the same pass,
at most once a second. They share what they read of Docker once: one listing and inspection of the
runner's containers. A poll that finds nothing of its job in the round asks Docker for itself. The
containers' usage is not in the round: it is sampled apart, on a thread of its own once a second, by
reading each container's cgroup files (no child process), so a slow listing delays no exit and no
admission; a poll reads the last sample.
_Avoid_: Batch, tick

**Written bytes**:
Block writes reported by the job's container cgroups, summed over devices. Job detail shows
the observed counts by container name for the current or last attempt, including after exit.
A container with no reading is omitted; a readable zero is zero. Distinct from **Device writes**.

**Device writes**:
Bytes reported written by a host's configured block device, sampled hourly from its Linux block counter. The UTC-day total assigns each observed counter delta to the day of the later sample; a reset starts a new baseline. The about-24-hour window sums complete deltas between samples, covers 23h15m–24h45m, and reports its actual span. Unknown readings are not zero.

**Runner use**:
What the runner process uses of its own: resident memory now, and CPU time (the process's and that of the
`docker` calls it has waited for) averaged since the service began to count. `wrq status --runner` and the
Hosts page's footer say it in one line, so the owner needs no Arcane to see it. Distinct from the **Job meter**,
which is the use of jobs.
_Avoid_: Footprint, self-monitoring

**Thread CPU report**:
The sampled CPU time of the runner process's threads, summed by Linux thread name since start and
for roughly the last minute, alongside the independently measured process CPU time. Unlike
**Runner use**, both figures exclude child processes.

**HTTP route cost report**:
The coordinator's process-lifetime counts, handler CPU, response bytes and approximate latency by
HTTP route template and response status class (such as 4xx). It never groups by a request's job ID, query or client.
