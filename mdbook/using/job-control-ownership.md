# Who can control jobs

You can read jobs from other worktrees. To change a job, use the worktree that submitted it. For a shared model job, the manager also checks the worktrees that hold references to it.

**A worktree path is not proof of identity.** The CLI sends its path and the manager compares it with the job's source. The manager does not authenticate that path.

| Action | Worktree check |
| --- | --- |
| Read logs, `ls --all`, `status`, `queue status` or `wait` without a lease | None. The Web UI and `GET /api/v1/jobs` can show other worktrees' jobs. |
| `cancel`, `priority`, `tla pause`, `tla resume` | The manager checks the worktree. A Manager credential can override the check except for `priority`. |
| Acquire or renew a foreground lease | The manager checks ownership before granting a lease on a live job, recording a new reference or accepting a `wait` with a lease. |
| `tla freeze`, `tla unfreeze`, `tla hold`, `tla release` | No worktree check. Job kind and state still matter. |
| `queue hold`, `queue release`, `reload` | Reserved for the owner or Manager by operating policy. The runner does not enforce that restriction. |

#### `jobs.worktree-scope`

Without an override, HTTP and exec both refuse another worktree’s `cancel`, `priority`, `pause` and `resume` with the same ownership error and process code 64.

#### `jobs.lease-scope`

Plain `wait` can observe another worktree’s job. Acquiring a foreground lease on a live job or waiting with a lease requires ownership.

#### `jobs.manager-override`

A valid Manager credential permits cross-worktree cancellation, pause and resume. With `manager_credential_file` configured, omitting the worktree does not bypass the check, including for the Web UI.

Without that setting, the manager accepts those requests without a worktree.

With a client URL, `wait` follows output over HTTP and `run` renews its foreground lease through `POST /api/v1/client/lease`. Without a URL, or if the first connection cannot open, the client uses exec. Both routes use the same ownership check.

Agents must follow the job ownership rules in `AGENTS.md` even when a request would succeed. See the manager's [job checks](https://github.com/martynovs/wrq/blob/main/crates/wrq-manager/src/core/manager/controls.rs) and [queue checks](https://github.com/martynovs/wrq/blob/main/crates/wrq-manager/src/web/http_adapter.rs).

## Manager job controls

The **Manager credential** authorizes `cancel`, `tla pause` and `tla resume` across worktrees. It does not change which job kinds or states accept each command.

Pass `--manager-credential PATH` on the control command or set `WRQ_MANAGER_CREDENTIAL_FILE` to the path of a private file with mode `0600` outside every repository. The CLI sends the value only over HTTPS or through exec's standard input. It never mounts the file into a job or puts it in the job's environment.

Do not give untrusted jobs access to the container daemon socket or external host mounts. They could read host files, including the credential.

#### `jobs.credential-isolation`

An ordinary job does not receive the Manager credential in its environment or mounts.

#### `jobs.bulk-scope`

`cancel --all` requires a Manager credential and targets eligible jobs only in the current worktree or the exact `--project` named by the caller.

For CI jobs, use the project shown by `wrq ls`, such as `owner/name` or `repo-<id>` while the name is unresolved.

#### `client.bulk-reply`

If the bulk cancellation reply is lost, the CLI reports an unknown outcome rather than retrying and potentially cancelling newer jobs.

The manager compares the credential with its own file in constant time. A refusal does not distinguish an absent, unreadable or incorrect credential. Each applied action appears in the job note and manager log.

## Control refusal inventory

For client commands available over both HTTP and exec, the manager returns the same error text and code on either route. The CLI prefixes the message with `wrq:` on stderr. These are **process exit codes**, not HTTP status codes:

- **64**: invalid usage or a refused control.
- **69**: connection failure after retries.
- **70**: I/O, storage or runner failure.

If another worktree owns the job, the manager reports `job <id> belongs to worktree <worktree>`. This applies to the checked controls above, including attempts to acquire a foreground lease on an existing live model job.

The following messages all return **64**. For a state error, check `wrq status <id>` before retrying.

| Command | Refusal message |
| --- | --- |
| `cancel` | `unknown job id` |
| `cancel --all` | `cancel --all requires a Manager credential` |
| `priority` | `only a queued job can change priority` |
| `tla pause` | `only a running job can pause` |
| `tla resume` | `only a paused or OOM TLA job can resume` |
| Resume without a checkpoint | `job has no kept checkpoint; submit it again with a larger size` |
| `wait` with a lease | `foreground lease does not match` |
| Acquire a second lease | `job already has a foreground owner; use wait` |
| `run` under the default TLA policy | `TLA jobs must use submit and wait` |
| `tla freeze` | `only a running job can freeze` |
| `tla unfreeze` | `only a running job can unfreeze` |
| `tla hold` | `only a queued job can hold` |
| `tla release` | `only a queued job can release` |

#### `jobs.container-controls`

Container jobs accept only `cancel` and `priority`. Model controls return code 64 and name the refused verb, for example `pause is refused: a container job accepts only cancel and priority`.

#### `jobs.pause-request`

A pause request marks a running model check as pausing. The request clears when the attempt finishes.

#### `jobs.manual-freeze`

A frozen model job releases its CPUs but retains memory. Unfreezing waits for the required CPUs.

#### `jobs.model-hold`

Holding a queued model job keeps it out of admission and shows the hold reason until release.

#### `jobs.queue-hold`

A held queue accepts submissions but admits no jobs, even after restart. Repeating a hold preserves the original reason and time. Releasing a free queue succeeds.

#### `jobs.reload`

A missing, malformed or invalid host configuration leaves the running configuration unchanged. The refusal names the file and cause and returns code 64. Storage and runner faults return 70.

See [job control acceptance checks](../development/acceptance.md#job-control-refusals) for how to interpret the linked tests.
