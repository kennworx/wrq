# Sizing and priority labels

Workflow `runs-on` labels (or GitLab job tags) declare the job's resource profile and scheduling hints against host-configured allowlists:

| Label | Effect |
|---|---|
| `cpu-N` | Requests `N` CPUs from the configured set (e.g. `1, 2, 4, 8, 16`) |
| `mem-N` | Requests `N` GiB memory from the configured set (e.g. `2, 4, 8, 16, 32`) |
| `priority-high` | Queues at priority `200` (ahead of normal submitted jobs) |
| `priority-low` | Queues at priority `0` (background) |
| `freeze-ready` | Opts the CI job into load-freeze eligibility |

#### `ci.sizing-labels`

`cpu-N` and `mem-N` select allowed sizes independently. Each omitted dimension uses the forge default, for example 4 CPUs or 8 GiB.

#### `ci.invalid-size`

A malformed, repeated or unlisted CPU or memory size prevents admission rather than selecting a default.

#### `ci.priority-labels`

`priority-high` sets queue priority to 200 and `priority-low` to 0 without changing the priority of other jobs.

#### `ci.freeze-opt-in`

Only a bare `freeze-ready` workflow label opts a CI job into load freezing. A job name, a host list or a label used for routing does not count.

#### `ci.invalid-freeze-label`

A duplicate or malformed opt-in such as `freeze-ready=yes` prevents admission.
