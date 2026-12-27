# Scheduling & Admission

`wrq` schedules every job through a single durable ledger (`wrq-core`) and multi-host placement on the manager. Each host splits its CPUs into three disjoint sets declared in host config:

| Set | Purpose | Sharing model |
|---|---|---|
| **Reserve** | Omitted CPU ids kept for the kernel, container daemon, CI runner, and `wrq` itself | Never assigned to jobs |
| **TLA** | Model-checking CPUs (`[cpus] tla`) | Exclusive `cpuset` pinning for TLA+ and Quint jobs; idle ids may be lent to container/CI jobs |
| **General** | Container and CI CPUs (`[cpus] general`) | Shared **tests pool**; every container gets the pool cpuset plus its hard CPU quota |

## Priorities, skip-ahead, and reservations

Jobs carry a numeric priority (defaults: container `100`, TLA/Quint `50`, forge CI configurable with `priority-high = 200` and `priority-low = 0`). Equal priorities run FIFO. A `--critical` job (authorized by `[critical]` allowlists on API arrival) orders ahead of all non-critical jobs, ignores non-critical reservations, and blocks non-critical skip-ahead.

A smaller job may skip ahead of a blocked larger job in its class, unless an aging reservation protects the head:
- **Memory reservation** (`[admission] reserve_after`, default 30 min, max 2 h) holds memory on the best eligible host when a queued job could start there but for memory.
- **CPU reservation** (`[admit_by_load] reserve_after_secs`, default 600 s) protects the oldest eligible general-side job's preferred pool once it has waited past the threshold.

#### `sched.admission`

The ledger isolates exclusive TLA/Quint CPU ids and full memory quotas from the shared tests pool, enforces declared-versus-measured CPU admission (including initial warmup and CPU/memory reservations), and never overcommits beyond configured host limits.

## Admission by measured demand and pool load

Container and CI jobs declare CPU and memory ceilings, yet spend much of their run below peak. Per-host switches control how aggressively pools pack work:

- **History admission** (`admit_by_history.cpu`, `admit_by_history.memory`, `admit_by_history.cpu_profile`): computes counted use from the last 10 eligible runs (keyed by project + job name, or repo + workflow + job for CI) using p90 CPU and peak memory + 10%, falling back to declared quotas below 3 samples. TLA and Quint jobs always count every running job at its full memory quota.
- **Load admission** (`[admit_by_load]`): compares a newcomer's declared CPUs against actual pool room (`target_load_pct`, default 85%, minus busy CPUs and active ramp declarations). During each running pool job's initial `warmup_secs` (default 60 s), the job counts at its full declared CPUs so simultaneous starts cannot overbook a host before they ramp up.
- **Disk floor** (`disk.min_free` / `disk.min_free_percent`, defaults 50 GiB / 10%): halts new admissions on a host while any monitored filesystem is below the floor, without disturbing running jobs.

## Lent pool and reclaim

When `lend_tla_as_pool` is enabled (and `lend_ci_as_pool` for CI jobs), idle TLA CPUs form a second shared pool for container jobs while no non-held TLA or Quint job is queued. New borrowers launch directly on lent CPUs (`Direct lent start`), and their cpuset grows automatically when a TLA job finishes.

The moment a TLA or Quint job can start (or thaw) except for ids held by borrowers, `wrq` **reclaims**: the runner updates every borrower container's `cpuset` to the tests pool without stopping it, and starts the model job only after every borrower has moved.

#### `sched.lend-reclaim`

With `lend_tla_as_pool` enabled, idle TLA CPUs form a lent pool for eligible container and CI jobs while no non-held model job is queued, and reclaim moves every borrower back to the tests pool before any TLA or Quint job starts or thaws.

## Pool load brake and overload freeze

Each shared pool tracks its 10-second and 60-second CPU load means independently:
- **Load brake** holds new admissions when the 10-second mean reaches the hold threshold (default 90%) and releases when it drops below the resume threshold (default 75%) while the 60-second mean is also below hold.
- **Overload freeze** (`freeze_on_overload`) pauses (`docker pause`) the lowest-priority, most recently started `freeze = true` (or `freeze-ready`) container job one at a time when sustained load and summed demand exceed configured thresholds. Frozen time does not count against the job's timeout, and jobs unfreeze in reverse order once load subsides.

#### `sched.load-freeze`

Pool load brakes hold new admissions when sustained load exceeds the hold threshold, and overload freeze pauses the lowest-priority, most recently started freeze-ready container job until contention subsides, then thaws in reverse order.

## Multi-host placement

Across a pool of hosts, the manager filters hosts by job kind, `platforms` contract, `allow_privileged` consent, disk floor, and capacity fit:
- **Container jobs** spread across hosts by general-side CPU and memory pressure, preferring a host that already holds the job's declared persistent volumes while it stays within the configured volume-affinity margin.
- **TLA and Quint jobs** pack with best-fit onto the smallest fitting contiguous TLA CPU run (tie-breaking round-robin) and stay pinned to that host across resumes because their checkpoint lives there.

#### `sched.placement`

Multi-host placement selects an eligible host matching the job kind, platform contract, privileged consent, disk floor, and capacity fit, preferring persistent-volume affinity within the configured margin for container jobs and pinning TLA/Quint jobs to their checkpoint host.
