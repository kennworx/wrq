# Scheduling & Admission

`wrq` schedules jobs through a durable ledger (`wrq-core`). The manager chooses a host, and that host's ledger decides which resources the job can use.

| CPU set | Purpose | Sharing model |
|---|---|---|
| **Reserve** | Kernel, container daemon, CI runner, and `wrq` itself | Not available to jobs |
| **TLA** | Model checking (`[cpus] tla`) | Exclusive CPU IDs for TLA+ and Quint; idle IDs can be lent |
| **General** | Containers and CI (`[cpus] general`) | Shared **tests pool** with hard CPU quotas |

## CPU sets and quotas

#### `sched.cpu-sets`

A host rejects repeated CPU IDs within or across its TLA and general lists. Jobs never receive IDs left out of both lists.

Group names like `p` and `e` are labels only. On a 32-thread hybrid host with performance threads 0–15 and efficiency cores 16–31, an operator might reserve 0–3, give 4–15 to TLA, and give 16–31 to general.

#### `sched.resource-request`

A container job must declare positive CPU and memory limits. A TLA or Quint job must specify a size. A rejection names the missing field.

The host supplies CPUs, memory and time caps for `small`, `medium` and `big` (defaults: 4, 8, 16 CPUs; 20, 45, 90 GiB; 5 min, 30 min, 3 h). TLA memory is a hard container limit with a matching `-maxmem` for tlx. Only an explicit `wrq tla resume --size` changes a TLA job's size.

#### `sched.admission`

Each running TLA or Quint job holds exclusive TLA CPU IDs, never general IDs. Starting another job cannot move it or reuse its IDs.

#### `sched.pinning`

For dedicated CPUs, the ledger chooses the shortest free run of consecutive IDs that fits. If none fits, it takes the largest runs first and fills the remainder from the shortest run that fits it.

#### `sched.pool-capacity`

A tests-pool job shares the general CPU set instead of owning individual IDs. By default, the sum of admitted CPU declarations cannot exceed the pool's size.

Each container gets the pool `cpuset` and a hard CPU quota equal to the job's declaration or its own lower cap. Sidecars keep their own quotas. Thread pools can size themselves to the pool; the quota limits each container even when admission uses measured demand.

#### `sched.memory-fit`

By default, the ledger admits a job only if its memory grant plus the running jobs' quotas fits usable host memory (total minus reserve). An exact fit is allowed.

#### `sched.memory-cap`

The tests and lent pools clamp ordinary container memory to `[container] memory_cap`. Exclusive CPU grants, including loans, use `exclusive_container_memory_cap_mib` instead, falling back to the container cap.

Status and the job page name the cap when it clamps a job.

#### `sched.tmpfs-cap`

For a job with a [tmpfs reservation](../reference/glossary.md#scheduling-pools--admission), the cap must permit the full declaration excluding tmpfs. If no route permits it, submission fails with the cap and memory split rather than reducing the grant.

#### `sched.reload`

A config reload changes future grants, not running jobs' admitted quotas. A CPU removed from the configuration stays busy while a job holds it.

## Priorities, skip-ahead, and reservations

#### `sched.priority`

Higher numeric priority gets free CPUs first. Equal priorities go in submission order. Containers default to 100 and TLA and Quint jobs to 50.

CI priorities are configurable per forge, with optional [priority labels](ci-labels.md). There are no per-agent quotas or supersede keys.

#### `sched.priority-change`

Only waiting jobs can change priority. A change preserves the job's original position relative to jobs with the same new priority.

#### `sched.critical-policy`

The API checks `--critical` on `run` or `submit` against the `[critical]` project, owner and repository rules. An empty policy denies critical status.

Critical status cannot be toggled later.

#### `sched.critical-order`

A critical job precedes all non-critical jobs regardless of priority or reservations. While waiting it blocks non-critical skip-ahead and can use idle lent CPUs despite a queued non-critical model job.

#### `sched.skip-ahead`

A job can skip blocked jobs on its home CPU side only if it requests fewer CPUs than each of them. A blocked CI job ineligible for lending does not keep an eligible container off an idle lent pool.

### Memory reservations

#### `sched.memory-target`

A job waiting longer than `[admission] reserve_after` (default 30 minutes) can reserve memory on at most one host where only memory blocks it. Placement keeps its eligible reservation or chooses the eligible host with the most free memory.

#### `sched.memory-reservation`

A memory reservation blocks later arrivals on the same CPU side and smaller requests on the other side that would consume the reserved memory. Without `[admission]`, ordinary skip-ahead applies.

The queue reports `held for <job>: needs N GiB, M free`. Running jobs finish normally.

#### `sched.memory-expiry`

The reservation ends at admission or `reserve_max` (default 2 hours) after activation. The same queue entry cannot renew it on that host.

### CPU reservations

#### `sched.cpu-reservation`

Under load admission, the oldest eligible general-side job takes precedence once its wait exceeds `reserve_after` (default `"10m"`, `"0s"` disables it). Age starts at durable submission or resume. Priority breaks age ties, then submission order.

#### `sched.reserved-pool`

The head reserves its full declaration in one pool. If it fits now, ordinary placement selects the route. Otherwise the ledger keeps the last eligible choice, initially the pool with the most actual room (tests on a tie).

The reservation can start before the first image check and lasts through that check, but not a known build or retry. A grant, withdrawal or loss of both eligible routes releases it. The next scan considers the remaining jobs. Model admission and reclaim are unchanged.

#### `sched.reserved-bypass`

A later job can use the other pool only if it preserves memory and log space for both jobs. If the head already fits but awaits its first image check, it must still fit at grant confirmation.

## Admission by measured demand and pool load

The per-host switches `admit_by_history.cpu`, `admit_by_history.memory`, `lend_tla_as_pool`, `lend_ci_as_pool` and `freeze_on_overload` default to off. Measured admission changes how much room a job counts against, not its kernel limits. Simultaneous bursts can slow jobs down; the job page shows throttled time.

### History and counted use

#### `sched.history-key`

Measured demand uses the last 10 attempts ending `passed`, `failed` or `oom` by default, excluding cancellations, timeouts and errors. Container history is keyed by project and job name; CI history by repository, workflow and job, not branch.

#### `sched.cpu-estimate`

The default CPU estimate is the median of the attempts' p90 CPU values, capped at the job's quota. Fewer than three eligible attempts count at quota.

#### `sched.counted-cpu`

With CPU history enabled, a waiting job counts at its estimate. A running job counts at the higher of its estimate and recent live peak (default 30 seconds), capped at quota. The pool must fit the sum including the newcomer.

#### `sched.memory-estimate`

With memory history enabled, the ledger estimates memory at the largest peak plus 10%, capped at quota. Fewer than three eligible attempts count at quota. Higher recent live use raises a running job's count up to its quota.

The history length, minimum attempts, CPU statistic, memory allowance and live window are host settings. Demand includes all of a job's containers.

#### `sched.counted-memory`

For measured memory admission, the counted memory of all running jobs and the newcomer plus the largest single gap between counted memory and quota must fit usable memory.

This margin lets any one job grow to its limit. Two simultaneous overruns can still exhaust memory. The ledger waits rather than evicting running jobs.

#### `sched.tmpfs-memory`

A waiting or running job with tmpfs counts at its full combined memory grant even with memory history enabled.

#### `sched.model-memory`

A TLA or Quint admission counts every running job at its memory quota. A pool admission always counts a running model job at its size's full memory.

### CPU profiles

#### `sched.profile-history`

Each ten-second profile bucket uses the configured CPU percentile across the most recent eligible attempts, capped at declared CPUs. Too few eligible attempts yield no profile.

Settlement stores elapsed CPU means for up to six hours, excluding buckets with fewer than five readings. The `admit_by_history.cpu_profile` switch defaults to off and requires `cpu`.

#### `sched.profile-fit`

Profile admission must fit every ten-second step through `cpu_profile_horizon` (default `"10m"`), starting running jobs at their elapsed times and the newcomer at zero. The first step also counts live peak up to quota.

Past a profile's end, the last bucket counts. Missing profiles or buckets count at declared CPUs.

### Actual room by pool load

#### `sched.load-room`

With `[admit_by_load]` enabled, a newcomer's declared CPUs must fit the pool's target capacity (`target_load_pct`, default 85%) minus busy CPUs and outstanding startup reservations, except in an idle pool.

#### `sched.load-readings`

Missing or expired load readings block shared-pool admission on an active host, even for a declaration that fits. An idle host can admit its first job without an initial reading.

#### `sched.idle-pool`

The full-size idle exception requires no members or uncertain inbound moves, fresh zero readings for both windows and no brake.

#### `sched.load-entry`

Busy CPUs use the larger of the 10- and 60-second means, at least the measured use of ramps covered by both. Until both windows cover a new start or inbound borrower, the ledger adds its measured use separately.

An inbound borrower keeps its remaining ramp reservation, or its burst reservation without fresh complete per-container samples. After the ramp, a measured staged borrower contributes only its use.

#### `sched.warmup`

During `warmup` (default `"1m"`, `"0s"` disables it), each starting job counts at declared CPUs by reserving only the part not yet measured. Reclaim resets placement confirmation but not ramp age.

#### `sched.ramp`

A startup ramp ends at `ramp_max` (default `"5m"`) or after two consecutive complete buckets at or below the profile's later-half median. Counting starts after the last startup bucket above that median, or at the first to reach it if none exceeds it.

The ramp reserves the remaining clean startup profile's peak before the cap, falling back to declaration for missing data. Early quiet release also needs a complete measured 60-second window and a remaining startup profile covering at least the next 60 seconds before the exact cap, all at or below a quarter of the declaration.

#### `sched.overbooking`

Overbooking requires both the pool's 10- and 60-second averages below `admit_below_load_pct` (default 70%). Low host-wide load or spare room on another runner cannot substitute.

#### `sched.load-routing`

Each eligible pool uses its own load. A fit by declaration beats overbooking, including a lent fit over overbooking tests. Tests wins a tie. The selected pool must still fit at confirmation.

#### `sched.load-settle`

After an overbooked admission, another in that pool waits for start confirmation and at least `settle` (default `"30s"`) after confirmation.

An overbooked ramp can hold the next overbooked admission while neither live use nor its peak has been observed. With measured use, the actual-room check accounts for the ramp instead.

#### `sched.start-confirm`

When `start_confirm` expires (default `"2m"`), an unconfirmed grant returns behind waiting jobs only with proof that the runner no longer holds it. `"0s"` disables the fence.

Runners without the fence use ordinary start and host-loss rules.

#### `sched.pool-wait`

When neither eligible pool can admit a job, the queue identifies both blockers. For a CPU reservation it reports the best eligible pool's measured room and any separate blocker.

A tests-only wait can show target, busy CPUs, ramp and staged borrower reservations. These numbers describe current room, not a predicted start time.

### Telemetry and disk space

The runner reads active container cgroups once a second. Each ten-second sample includes mean and maximum CPU and memory, `memory.peak` when available and the throttled counter. A final sample covers the partial interval before exit. Totals and rollups weight samples by duration.

After an empty container listing with no known work, the runner checks again after ten seconds or half the engine stall limit, whichever is shorter. If the limit is disabled, it checks after ten seconds. A new launch or a failed listing restores the one-second cadence. Host CPU sampling continues throughout.

A connected runner samples CPU load every second. When the pool is idle and
load stays low and steady, the manager can let it report every other sample.
The runner reports a change into or out of exact idle immediately. The manager
checks for a replacement reading before the five-second freshness limit. A
missing report never extends the lifetime of the last one.

The manager's **metric store** is a separate SQLite file beside its main store. It uses OpenTelemetry names behind a `SampleStore` interface. The manager host's default retention is 14 days for raw samples and one year for one-minute rollups.

The manager samples host and pool allocations every five seconds. It saves readings while jobs are waiting, running or frozen, plus the first idle reading after work ends. It also saves manager CPU, thread and HTTP usage for minutes that included work.

Stats includes idle readings from memory. They count toward the averages until they age out or the manager restarts. A restart loses those idle readings, not the saved job history. Retention can still write to disk when older data expires.

At settlement, **run figures** include CPU mean, median, p90 and peak, memory peak, throttled time and frozen time. Memory peak sums each container's highest `memory.peak` (or sampled peak if unavailable), with the highest sampled aggregate as a floor. Pool and host figures include use, overcommit ratio, throttled and frozen time, reclaims and freezes.

#### `sched.disk-floor`

If any reported write filesystem falls below the larger of `disk.min_free` (50 GiB) and `disk.min_free_percent` (10%), the host accepts no new jobs until space recovers. Running jobs continue.

## Lent pool and reclaim

### Exclusive loans

#### `sched.exclusive-loan`

With exclusive lending enabled, a container that cannot use general CPUs may borrow its entire request from idle TLA IDs up to the host cap. Any queued model job, even held or waiting for memory, blocks new ordinary loans.

#### `sched.loan-topology`

With known topology, an exclusive loan uses whole performance cores of the required kind without mixing, counting every borrowed thread against the cap. Without trustworthy topology it uses logical TLA CPUs.

### Shared loans

#### `sched.lent-pool`

`lend_tla_as_pool` replaces exclusive loans with a second shared pool of idle TLA CPUs, without the loan cap. Ordinary borrowers must match any required core kind and wait while a non-held model job is queued.

#### `sched.ci-lending`

CI jobs use the tests pool first and may borrow only when `lend_ci_as_pool` is enabled. That switch requires `lend_tla_as_pool`.

Compose and the filtering engine socket use the admitted CPU set. The socket synchronizes moves with container creation so existing and later workflow containers use the published set.

#### `sched.direct-start`

New borrowers start directly on their admitted lent CPUs, independently of the tests brake. The ledger saves launch IDs before Compose runs and blocks reclaim until the start settles.

A successful create clears uncertainty but does not finish the start. A legacy staged start known to be on tests CPUs needs no move.

#### `sched.lent-uncertainty`

An unresolved failed create keeps its CPU reservation through recovery and blocks conflicting host layouts until a verified local-engine host reboot and fresh cleanup.

#### `sched.lent-growth`

When a model job ends, a borrower's CPU set grows only by newly idle TLA IDs that satisfy its required core kind, if any.

#### `sched.lending-disable`

Disabling lending stops new borrowers. Existing borrowers can still gain idle IDs and must remain reclaimable until they finish.

### Reclaim

#### `sched.lend-reclaim`

When only lent IDs block a model start or thaw, the manager waits for the owning runner to confirm that every borrower has moved to the tests pool. Borrowers keep running and unused IDs remain lent.

#### `sched.reclaim-failure`

A failed move keeps the model job waiting with the reason until a later retry succeeds. Each failed retry counts separately from applied reclaims.

#### `sched.host-reclaim`

Loans and moves stay on the selected host. A model job on another host neither moves nor waits for those borrowers, even when CPU numbers match.

#### `sched.reclaim-loss`

After host loss, potentially occupied TLA IDs stay reserved across restart until the owning runner proves cleanup or that the attempt never started.

## Pool load brake and overload freeze

#### `sched.load-brake`

Each pool stops admissions when its 10-second mean reaches `hold_pressure_pct` (default 90%). It releases the brake only when that mean is at or below `resume_pressure_pct` (75%) and its 60-second mean is below hold.

The [load-admission rules](#admission-by-measured-demand-and-pool-load) still apply after release. Stats reports brake time, overbooked admissions and time overbooked.

### Load freeze

#### `sched.freeze-opt-in`

Only containers with `freeze = true` may be frozen under either policy. CI jobs with the [freeze-ready label](ci-labels.md) may be frozen for pool load, never by `freeze_on_overload`.

#### `sched.load-confirm`

For load freezing in an overbooked tests pool, the manager uses the owning runner's sample age and instance identity. It waits for confirmation and a fresh reading before acting on another job.

#### `sched.ci-freeze-cap`

When observed cumulative frozen time reaches the forge's `freeze_cap` (default `"2m"`), the manager requests a CI thaw. Observation and thaw can take longer; the forge's timeout keeps running.

### Overload freeze

#### `sched.load-freeze`

With `freeze_on_overload`, the ledger pauses one eligible tests-pool container at a time, lowest priority first and newest start first on ties, while mean live use reaches 95% over 30 seconds and summed measured demand exceeds 1.5 times capacity. Thaw proceeds in reverse freeze order.

#### `sched.overload-thaw`

With other jobs running, thaw requires live use below the freeze threshold and demand including the returning job at most 1.2 times capacity. A job alone can thaw even if a reload made it oversized.

The thresholds and window are host settings. The ledger skips a reclaimed job too large to thaw under the configured demand limit.

#### `sched.freeze-accounting`

An overload-frozen job stops counting toward CPU demand but keeps its memory. It blocks new tests-pool starts, not direct lent starts, until thaw is confirmed.

Frozen time does not count toward `wrq`'s timeout. The job page shows frozen time, and the drain view counts overload-frozen jobs.

## Multi-host placement

#### `sched.capacity`

Submission fails if the request could never fit any configured host. A request that fits but is temporarily blocked waits for capacity.

#### `sched.placement`

The manager places jobs only on available hosts that accept the job kind and source and have room in their own ledger. Waiting reasons distinguish host exclusions from resource shortages.

#### `sched.platforms`

A container job must declare `platforms` in a mixed-platform pool. Omission in a single-platform pool selects that platform. Only matching hosts qualify; a list matching none is refused with the pool's platforms.

For example, `["linux/amd64", "linux/arm64"]` promises compatibility for source builds, private or local base images and every sidecar. Placement does not infer compatibility from Compose or image metadata or contact a registry. The job and attempt retain the declaration.

#### `sched.privileged`

A privileged container service needs job-file consent and `allow_privileged = true` on the selected host, not just the manager. If no host permits it, the refusal names `allow_privileged`.

#### `sched.spread`

Container placement favors lower general-side CPU and memory pressure, using counted CPU demand when history admission is enabled rather than treating busy TLA CPUs as general load.

#### `sched.volume-affinity`

An eligible host holding the job's declared persistent volumes takes precedence only within the configured volume-affinity margin of the best host.

#### `sched.model-fit`

TLA and Quint placement favors the smallest fitting contiguous run of TLA CPU IDs, rotating equal choices round-robin.

#### `sched.model-pin`

A model resume stays pinned to its checkpoint host. If that host is unavailable, the job waits rather than moving to another host.
