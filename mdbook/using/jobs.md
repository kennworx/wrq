# Jobs, Models & Checkpoints

<a id="job-kinds-and-identity"></a>
Every job has a numeric priority, a CPU and memory request, and source metadata
(project, worktree, branch and owner label). Its kind determines how wrq
identifies the work and tracks each attempt.

- **Container jobs** (`container`) get a new ID with every submission. The runner
  observes the Compose project through the container engine. It records the exit
  code, `OOMKilled` flag, CPU and memory use, and time since the last output.
  The image needs no wrq supervisor.
- **Model checks** (`tla` and `quint`) run a supervisor (`wrq exec`) inside
  the container. It enforces the timeout and records the result in a common
  format with checker-specific details.

| If you want to… | Read |
|---|---|
| Run a command or a Compose project | [Container jobs](container-jobs.md) |
| Interpret the result of `wrq run` or `wrq wait` | [Outcomes and exit codes](cli-commands.md#outcomes-and-exit-codes) |
| Choose a model size or resume a paused check | [TLA+ and Quint model checking](model-checking.md) |
| Reuse an installed toolchain across runs | [Shared tools volume](container-jobs.md#shared-tools-volume) |
| Understand how a runner recovers running jobs after a restart | [Attempt identities and ledger ownership](attempts.md) |

For a worked example, start with [a Compose job with a database](compose-db.md). If your job needs a custom image or extra host permissions, see [Job base images](job-base-images.md) and [Privileged containers](privileged-jobs.md).

#### `jobs.container-id`

Submitting the same container job twice creates two distinct job IDs. This differs from [retrying a request with the same ID](../reference/job-list-api.md#submitting-a-job).

<a id="model-identity-and-reuse"></a>
**Model identity and reuse**

#### `jobs.model-identity`

The model content ID covers inputs, checker identity, options and pass/fail expectation. wrq rejects a submission whose ID or checker identity does not match. For Quint the identity includes the Quint commit and Apalache version, so a pin change invalidates earlier verdicts.

#### `jobs.model-cache`

For the same model ID, wrq can reuse a finished verdict across worktrees. It starts another attempt after a timeout, cancellation, OOM or host error, or when the submitter bypasses the cache.

**Job lifecycle.** The core manages the queue, ledger, container
lifecycle, logs and retention. Each kind supplies pure functions to expand the
declaration into a container job (`expand`), request resources at admission
(`request`), estimate completion time (`estimate`) and present results in the
CLI and Web UI (`render`).

After an attempt, `settle` uses the recorded facts to end, retry or pause the
job. If wrq stops before it finishes that decision, it can safely repeat it
on the next start.
