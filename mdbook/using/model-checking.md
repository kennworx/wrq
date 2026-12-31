# TLA+ and Quint model checking

TLA+ and Quint jobs share `ghcr.io/martynovs/wrq-model-check:{{#include ../../docker.compose/model-check-image-tag:1}}`.
The tag comes from [the image pin](https://github.com/martynovs/wrq/blob/main/docker.compose/model-check-image-tag).
The in-container supervisor (`wrq exec`) runs tlx by default or TLC when selected for the job. See [model identity and reuse](jobs.md#model-identity-and-reuse) for how the checker affects caching.

## Sizing and progress

The host controls the [CPU, memory, and time caps per size](../operating/scheduling.md#cpu-sets-and-quotas).

#### `jobs.model-size`

A submitted size overrides the declared size. Without either, wrq picks the smallest size whose time cap covers the last complete run of this project, job and configuration, multiplied by the host factor (default 1). Without matching history it starts at `small`.

#### `jobs.model-progress`

While the checker runs, the supervisor records search depth and state counters in a level series for live progress and run history.

#### `jobs.model-estimate`

wrq withholds an ETA until it has enough levels to estimate completion and marks estimates from TLC's lower-resolution samples as coarse.

## Quint preparation

#### `jobs.quint-prepare`

Quint compiles the model inside the job container before the supervisor runs the selected checker. Preparation counts toward the job's time and disk caps; a failed preparation cannot start the checker.

wrq builds the image with pinned upstream Quint plus `docker.compose/quint-emit-dir.patch`. The patch adds `quint verify --emit-dir`, which exports the compiled module, a cfg with a `--constraint` option for the state constraint, and the Apalache standard modules tlx needs. wrq omits `--server-endpoint`: patched Quint chooses a free loopback port in each container's own network namespace.

#### `jobs.quint-invariants`

Quint invariant expectations match `q_inv_<Name>`, not the combined `q_inv`; temporal expectations match `q_temporalProps`. The supervisor removes `INVARIANT q_inv` only when named invariants also appear, since the checker reports only the first violation.

## Outcomes

#### `jobs.model-verdict`

Without `must_fail`, a clean checker exit passes and a violation is `unexpected`. With `must_fail`, only a violation of the exact named property in the checker diagnostic passes. A clean exit or a different violation is `unexpected`.

#### `jobs.checker-exit`

wrq classifies checker exits 10–14 as violations, parse or semantic errors as failures (exit 65), and an incomplete check such as termination without an exit status as an error, not a verdict.

#### `jobs.supervisor-exit`

If supervisor facts are missing after a nonzero supervisor exit, wrq preserves the exit status and reports the available log diagnostic.

#### `jobs.model-oom`

When the container exceeds its memory limit, wrq reports `oom` for that job and recovers a usable published checkpoint if one survives.

## Time and disk caps

#### `jobs.model-time-cap`

At the time cap, the supervisor allows the checker a grace period to reach a complete checkpoint. A final verdict during that interval takes precedence over pausing.

#### `jobs.model-backstop`

If the supervisor fails to stop the job, the runner stops a check still running a minute past its time cap and checkpoint grace period. Recovery counts time from earlier attempts.

#### `jobs.model-disk-cap`

At the size's disk cap, the supervisor stops the checker without waiting for the next checkpoint. Quint's emitted files count toward the cap. A retained complete checkpoint permits a pause naming the disk cap.

#### `jobs.model-no-checkpoint`

If a cap stops the search without a complete checkpoint to retain, the job ends in `error` rather than offering a resume.

When the job pauses, `wrq wait` returns 75 with resume instructions and the report includes the probe's verdict. Increasing `--timeout` does not raise the disk cap. After a disk stop, use `wrq tla resume ID --size SIZE` with a larger disk cap. If no compatible size has enough room, ask the host operator to raise `disk_cap` for the current size.

## Checkpoints and resume

#### `jobs.resume-order`

A resumed check goes first on its assigned host without interrupting jobs that are already running. Idle capacity elsewhere does not move a pinned resume.

#### `jobs.checkpoint-retention`

The supervisor keeps a durable copy of the last verified checkpoint. An incomplete or changing replacement cannot displace it, and losing the scratch directory does not destroy it.

#### `jobs.tla-resume`

Only a paused or out-of-memory TLA+ or Quint job with a retained checkpoint can resume. wrq refuses unknown IDs, container jobs, queued or running jobs and missing checkpoints.

Resumed jobs go ahead of normal queue order.

#### `jobs.resume-state`

A resumed check continues the saved search and level series, counts prior running time against the cap and reuses Quint's emitted files. Its size, `--memory` and `--timeout` determine the new memory and time limits.

#### `jobs.resume-workers`

TLC reuses the saved fingerprint (`-fp`) and worker count and refuses a `--size` with a different CPU count. tlx can use the new size's worker count.

TLC refuses more workers and can give a wrong count with fewer. Use `--timeout` and `--memory` to change those limits without changing CPUs. The page and `wrq status` show the active threads against the CPUs.

#### `jobs.resume-retry`

If a resumed attempt cannot start, wrq returns the job to paused with the original checkpoint, prior running time and progress intact, so another resume can retry it.

If the supervisor exits without recording a verdict during a resume, the failed attempt keeps its exit status. The job stays paused as long as it has a checkpoint to retry.
