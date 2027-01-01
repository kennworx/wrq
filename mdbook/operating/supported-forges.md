# Supported forges

In `[forges.<name>]`, the `kind` setting tells the manager how to find waiting
jobs and start a runner for the selected forge. Here are examples:

| `kind` | Forge | One-job process |
|---|---|---|
| `github` | GitHub Actions | JIT by default, persistent registration with `reuse_registration = true` |
| `gitlab` | GitLab CI | `gitlab-runner run-single` |
| `gitea` | Gitea Actions | `gitea-runner daemon --once` by default, ephemeral with `reuse_registration = false` |

Keep forge API tokens **on the manager**. After admission the manager prepares
the GitHub, Gitea or GitLab listener credentials.
Forgejo can reuse a [stored registration](pool-operator.md#forge-ci).
Only the selected host gets the launch credentials, not the manager's API token.

Upgrade the manager and runners together with the queue drained. Older runners
cannot use the new launch credentials. Remove old API token mounts from execution
hosts after upgrading. Only allow trusted hosts: reusable runner credentials
can claim other matching jobs.

## Reusing GitHub and Gitea registrations

A fresh container runs each admitted job. The manager leases an identity to
only one attempt at a time. Concurrent jobs may require several registrations.
A different named forge, API, repository, runner group, image or set of labels
gets a separate pool. Reordering the same labels does not create a new pool.

The manager checks idle registrations with the forge before using them again.
A busy registration is skipped. A failed API lookup stops the launch. The
manager releases a lease only on proven non-start or after local cleanup and
a matching terminal result. A timeout, restart or lost reply alone never
releases it. The next admission can use a different identity.

Protect `registration-leases/` and its backups as secrets. If an identity is
stuck, stop admissions, confirm its listener has stopped and reconcile any
job it took. Revoke that runner in the forge before removing its credentials.
Never copy an active pool to a second manager or restore it while old
listeners might still be running. Use single-use registrations for untrusted
jobs: `--once` limits the process, not the credential.

See [GitHub setup](github-ci-launch-and-claim.md) and
[Gitea claim checks](ci-claim.md#cigitea-registration).

#### `ci.named-pollers`

The manager polls each configured forge by name. A pool rejects duplicate definitions of the same GitHub, GitLab or Gitea entry across hosts.

#### `ci.forge-webhook`

An authenticated [forge webhook](pool-operator.md#use-webhooks-for-job-discovery)
requests a poll of that forge alone. The payload cannot submit, authorize or
withdraw a job. Deliveries during a poll request one follow-up. Polls start at
least one second apart and continue at `poll_interval` if notifications stop.

#### `ci.routing-label`

When a forge specifies `job_label`, only jobs requesting that label enter the queue.

#### `ci.private-launch`

The public job record excludes the private CI launch request. The runner's Compose file must not contain the manager's polling token.

#### `ci.gitlab-policy`

GitLab intake requires an accept policy. A tag cannot pass as a branch, and a merge request needs an allowed event, branch and actor.

#### `ci.gitlab-launch`

The manager reuses one locked project runner per forge, GitLab API URL, numeric
project ID and exact tag set. Tag order does not matter. A missing project ID
prevents launch. Use a project token with `read_api`, `create_runner` and
`manage_runner` on the manager. Use a dedicated routing tag such as `wrq-ci`.

Each admission starts a separate `gitlab-runner run-single` process. GitLab
may assign any waiting job whose tags are a subset of the runner's tags.
Intake filters alone do not restrict what GitLab can assign.

#### `ci.gitlab-claim`

The job ID, registered runner ID and that listener's GitLab system ID must all
match. A missing or mismatched claim after retries means `error` even when the
listener exits successfully.

#### `ci.gitlab-cleanup`

Normal completion and failed starts keep the registration for reuse. Protect
`gitlab-runners/` in the manager state and its backups like a credential store.
The manager checks the scope and token before reuse. It refuses changed tags
or a broadened project scope. It can reset an invalid token on the same runner.

If the manager loses a creation reply, it looks for the saved description in
the project's runners. GitLab does not guarantee exactly-once creation: a late
request can finish after a retry. If several runners match, stop admission,
check the IDs and remove confirmed duplicates in GitLab before retrying.
When retiring a forge, delete its runners in GitLab to revoke their tokens.
