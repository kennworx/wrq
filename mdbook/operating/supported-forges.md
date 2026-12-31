# Supported forges

In `[forges.<name>]`, the `kind` setting tells the manager how to find waiting
jobs and start a runner for the selected forge. Here are examples:

| `kind` | Forge | Ephemeral runner |
|---|---|---|
| `github` | GitHub Actions | GitHub Actions JIT runner (single-use) |
| `gitlab` | GitLab CI | `gitlab-runner run-single` |
| `gitea` | Gitea Actions | `act_runner` one-job |

Keep the polling token **on the manager**. How runners get their registration
depends on the integration and the [pool configuration](pool-operator.md#forge-ci).

#### `ci.named-pollers`

The manager polls each configured forge by name. A pool rejects duplicate definitions of the same GitHub, GitLab or Gitea entry across hosts.

#### `ci.routing-label`

When a forge specifies `job_label`, only jobs requesting that label enter the queue.

#### `ci.private-launch`

The public job record excludes the private CI launch request. The runner's Compose file must not contain the manager's polling token.

#### `ci.gitlab-policy`

GitLab intake requires an accept policy. A tag cannot pass as a branch, and a merge request needs an allowed event, branch and actor.

#### `ci.gitlab-launch`

For an admitted GitLab job, wrq creates a runner for the job's numeric project ID and keeps its runner ID for settlement. A missing project ID prevents launch.

#### `ci.gitlab-claim`

A GitLab conclusion counts only for the registered runner ID. If the job remains unclaimed after retries, wrq reports `error` even when the runner exits successfully.

#### `ci.gitlab-cleanup`

After a GitLab run or a failed start following registration, wrq requests removal of the ephemeral runner.
