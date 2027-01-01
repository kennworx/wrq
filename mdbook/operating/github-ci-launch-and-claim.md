# GitHub CI: launch and claim

wrq can admit a queued GitHub Actions job and start a fresh one-job runner container.
GitHub decides which matching job that runner actually receives. The adapter
checks below do not prove which jobs can reach the runner. If you cannot
establish that boundary, use read-only discovery instead of registering one.

For example, to inspect the named `[forges.ci]` entry without launching a runner:

```sh
wrq github check --config host.toml --forge ci
```

## Choosing between JIT and reusable registrations

Leave `reuse_registration` unset or `false` for GitHub's single-use
just-in-time (JIT) registration. This is the default and the safer choice for
jobs that cannot be trusted with a persistent runner credential.

To reuse the GitHub registration, set `reuse_registration = true` in the
named `[forges.<name>]` GitHub table. This reuses **only the registration**.
Each admission still gets its own container, work directory, resource limits
and filtered socket. No listener runs between jobs.

1. Install a trusted, unpacked [official Actions runner release][release] on
   the manager, outside all job trees. Set `WRQ_GITHUB_RUNNER_DIR` in the
   manager's environment to the absolute path containing `bin/Runner.Listener`
   and `externals`. The installation must be protected against modification by
   jobs. The manager needs the runner's runtime dependencies, executable private
   temporary storage and access to GitHub and the Actions service.
2. Use a matching runner image with a writable `/home/runner` working directory,
   `tar`, and an unconfigured `./run.sh` supporting [`--once`][once]. Pin and
   maintain compatible versions yourself: wrq disables automatic runner updates.
   The Actions runner still supports `--once` but warns of future deprecation.
   Switch to JIT before upgrading to a version without that option.
3. For repository scope use the default `runner_group_id = 1`. For organization
   scope grant read access to [runner groups][group-api] as well as registration
   access and set the intended group ID. The manager resolves its name for
   configuration and verifies membership. Use the standard REST base URL
   (`https://api.github.com` or `https://HOST/api/v3` for GitHub Enterprise
   Server); registration uses the corresponding repository or organization
   **web** URL.
4. Trust every workflow that can reach this runner and every execution host.
   A job that can read the runner's files could copy its long-lived credential.
   Fresh containers alone cannot protect that credential against malicious
   workflow code. Protect the manager's private registration storage and backups.

On first use the manager requests a scope-specific `registration-token`,
runs [unattended configuration][configure] in a private directory with no
default labels, and verifies the returned runner against GitHub. Neither
the manager token nor the registration token goes to the execution host.
The manager lends the saved runner files exclusively to one attempt. Reuse
requires the same named forge, API URL, scope, group, repository, image and
label set, plus a fresh check of the runner ID, name, effective labels, group
and offline, non-busy status. A busy or still-online runner is skipped; a
different registration may serve concurrent work.

A proven non-start returns the registration without deleting it. After
startup, only a verified terminal result for the expected job ID, runner ID
and name **and** confirmed local end and cleanup return it for reuse.
A lost reply, ambiguous assignment or missing cleanup leaves it unavailable,
even across manager restart. Reconcile such attempts before retiring their
credentials. Changing the setting back to JIT does not revoke existing
registrations: stop admissions, verify listener shutdown and claim status,
then remove retired runners at their original scope in GitHub.

## What the GitHub adapter checks

#### `ci.github-check`

`wrq github check` lists queued jobs without registering a runner. It reports sizes for eligible jobs and explains refusals without printing the token.

#### `ci.github-auth`

GitHub polling requires a valid `token_file`. The adapter rejects malformed tokens and unsupported App credentials before sending a request.

#### `ci.github-scope`

Discovery reads the configured repositories or lists non-archived repositories in the configured organization.

#### `ci.github-attempt`

Discovery reads jobs for the observed run attempt. A missing or invalid attempt, a mismatched job or a next-page link to another attempt invalidates the observation.

#### `ci.github-origin`

The poller rejects pagination links outside the configured API, runs from another repository and jobs whose commit differs from the run's.

#### `ci.github-policy`

Intake requires an accepted push, branch and actor from the same non-fork head repository. Missing required facts or a failed host accept rule keep the job out of intake but visible in discovery with the refusal reason.

#### `ci.github-rerun`

On a rerun, both the original actor and the rerun initiator must pass the actor policy.

#### `ci.github-cache`

A `304` reuses only a previously validated page and its paging links. The poller checks eligibility on cached data and discards cached observations when credentials change.

#### `ci.github-backoff`

The poller pauses on exhausted primary limits and secondary throttling, honoring `Retry-After` when supplied. A `403` permission denial alone does not trigger rate-limit backoff.

After a `401` the manager waits at least a minute before it retries the same
credential. It reports the rejection during that wait. Replacing the token
lets the next poll use the new credential immediately.

#### `ci.github-advisory`

Even a successful paginated GitHub listing is advisory. Absence from the combined run and job lists cannot authorize withdrawal.

#### `ci.github-jit`

By default, after admission the manager requests one just-in-time registration at the configured repository or organization scope with the selected runner group. GitHub JIT registrations are single-use, not shared between jobs. The manager saves the numeric runner ID before launch. A missing configuration or unexpected runner identity prevents startup.

#### `ci.github-kvm`

Only a configured `kvm_image` enables the `<job_label>-kvm` route. A job
must request exactly one route. Only sizing and priority labels may
accompany the KVM label. Only this route exposes `/dev/kvm` to the runner.
Ordinary jobs never inherit it, even at the same CPU size.

Use `repositories` for KVM. An organization registration could accept a job
from another repository after the manager has mounted the first repository's
caches, so wrq skips KVM jobs on organization-scoped forges.

The KVM route runs only on the host whose forge table enables it. Changing
that forge table or the host's accept list withdraws queued KVM requests on
reload or restart. A fresh poll must check eligibility again, including
both actors on a rerun. If the host caps memory below the requested size,
the manager refuses the start before registering a runner.

The KVM route mounts `wrq-tools` and gives the Cargo registry, sccache and
nested gate disk persistent volume keys scoped to the GitHub instance and
repository. Ordinary jobs do not inherit these mounts. Enable this route
only for workflows trusted to write the host's shared tools and the
project's caches.

#### `ci.github-bootstrap`

The executing host gets the JIT configuration or leased runner files over the private runner connection, not the manager's API token or its file path. The GitHub runner uses the attempt's filtered socket mounted read-only. The configuration is copied into the container through a transient file, omitted from Compose and saved job records, and redacted in debug output. A `ca_file` bind mount still requires placement on the settings host.

#### `ci.github-result`

The manager retries a pending job after the local attempt ends. It accepts a recognized terminal conclusion only for the expected GitHub job ID, saved numeric runner ID and runner name. An unconfirmed claim turns an otherwise successful local exit into `error`.

#### `ci.github-cleanup`

For JIT only, the manager requests removal by numeric ID after a definitive start failure or when every check after local cleanup reports the job queued without a runner. A lost registration reply does not authorize another registration. A lost start reply alone does not authorize removal. Reusable registrations are never deleted by these checks.

## Running the E2E VM

The same manager polls both routes. On the forge's Linux AMD64 job host,
use a rootless engine with KVM access to build the VM image from the
existing Actions runner image. The
runner base must provide the wrq job tools, `./run.sh` in its working
directory and no embedded credentials. To show step output in wrq, the
listener image must forward the Actions runner's **masked job log** to
container stdout. Without that bridge, wrq captures only listener messages.
Never forward raw diagnostic traces or unmasked command output.
The guest uses the host's promoted
[generic job image](job-host-operator.md), not the Actions runner filesystem.

```sh
docker build --target vm -f docker.compose/e2e.Dockerfile \
  --build-arg CI_BASE_IMAGE="$GATE_RUNNER_IMAGE" -t wrq-github-kvm:current .
```

Set these keys in the existing GitHub forge table before enabling the
workflow. Only enable the route for repositories where every workflow
that could claim the registration is trusted to access KVM. Labels alone
are not an authorization boundary.

```toml
job_label = "wrq-ci"
kvm_image = "wrq-github-kvm:current"
cpu_values = [4, 8]
memory_values_gib = [8]
```

The E2E step checks out the pushed commit and boots the VM in the same
container. It needs no wrq client, manager URL or host engine socket.
Without `kvm_image` the manager leaves `wrq-ci-kvm` jobs unclaimed.

## Launch: admit first, then register

**Production safety requirements, not implemented guarantees.** The rest of
this chapter describes the stronger protocol needed for safe operation.
In particular, checking the intended job at settlement does not identify a
different job the runner may have taken. Current cleanup does not establish
that the runner never took work.

The following example uses the default JIT mode. Use a single-use runner
container and hold its reservation until you verify the assignment.
[Matching labels alone do not identify a job](ci-claim.md#when-a-runner-receives-a-different-job).
The following rules apply to GitHub Actions.

1. Discover jobs for a specific run attempt. Identify work by named forge,
   repository ID, run ID, run attempt and job ID, not workflow title or commit
   alone. Separate run and job reads are not an exhaustive routing inventory.
2. Apply the same eligibility policy before reserving capacity, recheck before
   registration and before enabling the listener, and apply it to the actual
   claim as well. Require an accepted `push`, branch and actor, the same non-fork
   head repository, and an accepted rerun initiator on a rerun. Apply any other
   host accept-list tests; missing required facts fail closed. Keep refused jobs
   in discovery for diagnostics and for reasoning about routing: filtering them
   out of admission does not make them unclaimable on GitHub.
3. Only launch for the head eligible job in the compatible claim set, using
   wrq's queue order (not GitHub's REST page order). Don't pass a blocked head
   by offering another runner that could take it. Serialize overlapping offers
   within a routing scope, including across hosts and named tables that reach
   that scope. Do not start two attempts for the same observed job. When the head
   is eligible but does not fit, show the blocker; when the routing scope cannot
   exclude refused or oversized claims, wait without registering. A snapshot
   with one matching job is not isolation against a later arrival.
4. Reserve through the ordinary host ledger before making any remote mutation.
   Retain a grant large enough in **both** CPU and memory for every job that
   GitHub can assign to this registration, not just the intended head. Use the
   same validated label sizing rules as intake, including default sizes for
   permitted subsets. If the bound cannot be established or admitted, don't
   launch. Persist the launch identity, scope, intended job, grant and unique
   runner name before the create request; persist the returned numeric runner
   ID before starting the listener. The launch ID remains the local attempt,
   log and filtered socket owner even if a different job takes the grant.
5. Offer only the admitted job's validated custom labels: one route (`wrq-ci`
   or `wrq-ci-kvm`), `cpu-N`, `mem-N` and `priority-high` or `priority-low`.
   Only the ordinary route accepts `freeze-ready`.
   Never combine candidates' labels or add an extra per-job label. The
   [Main gate](https://github.com/martynovs/wrq/blob/main/.github/workflows/gate-main.yml)
   requests `wrq-ci`, `cpu-4`, `mem-8` for the gate and `wrq-ci-kvm`,
   `cpu-8`, `mem-8` for the [VM job](../development/acceptance.md#what-blocks-a-main-build).
   Each requests `priority-high`.
   Both queue at priority `200`. Do not add `freeze-ready` or freeze either job
   by default. Priority and freezing are wrq policies, not GitHub ordering or
   pause controls. Check the effective label set. The API
   describes the input as *custom* labels and makes no guarantee about built-in labels.
6. Create **one** just-in-time registration and use its configuration once in a
   fresh, capacity-one GitHub Actions runner container. GitHub [documents][jit-start]
   starting `run.sh` with `--jitconfig` and automatic removal after at most one
   job. The isolated bootstrap must keep that argument out of container metadata
   and other jobs' process views.

   Reuse the filtered CI
   Docker socket, quotas, scoped volumes, network and owned-object cleanup;
   no raw host Docker socket, privileged escape, or manager credentials
   in the runner or its workflow containers. Enforce the retained grant on the
   runner and its job containers from first start.

   Treat the JIT configuration
   as a secret: deliver it only to the isolated bootstrap through a transient
   protected channel, not a persisted Compose declaration, inspectable command
   or environment, or saved attempt. Check this with the runner image you use.

```mermaid
sequenceDiagram
    participant G as GitHub Actions
    participant C as Manager / named forge
    participant L as Host ledger
    participant R as Isolated JIT runner
    C->>G: Discover queued runs and exact-attempt jobs
    C->>C: Check accept list, compatible head and routing
    C->>L: Admit and retain the pre-claim grant
    C->>G: Create one JIT configuration
    G-->>C: Runner ID and private bootstrap configuration
    C->>R: Start with filtered Docker socket and retained limits
    G->>R: Assign a matching job, not necessarily the intended job
    R-->>C: Trusted runner observation (if available)
    C->>G: Verify actual job, run attempt and runner identity
    C->>R: Apply and confirm verified limits
    C->>L: Reattribute grant and release only confirmed excess
```

### Registration scope and credential references

Use the narrowest scope that covers the intended workflows. The scope is part
of the registration identity, including when reading or deleting the registration.

| Scope | JIT request | GitHub App installation token or fine-grained PAT | Classic PAT from an administrator |
| --- | --- | --- | --- |
| [Repository][repo-jit] | `POST /repos/{owner}/{repo}/actions/runners/generate-jitconfig` | Repository **Administration: write** on the target repository | `repo`; repository admin |
| [Organization][org-jit] | `POST /orgs/{org}/actions/runners/generate-jitconfig` | Organization **Self-hosted runners: write** | `admin:org`; organization admin (endpoint docs also require `repo` for a private repository) |

Both endpoints require `name`, `runner_group_id` and `labels`, accept optional
`work_folder`, and return `201` with the runner record and `encoded_jit_config`.
Neither takes a job ID, attempt, actor, branch or commit as a routing constraint.
Check `runner_group_id` against the intended group rather than relying on a
default. Use the corresponding GET and DELETE by numeric runner ID from the
same [runner REST documentation][runners]. For an organization, review every
repository and workflow that can use the group, not just those the manager polls.

**Launch and `wrq github check` also require `token_file`.** Use an absolute
path in `[forges.<name>]` and a protected file (mode `0600`) readable by the
manager and by the process running `wrq github check`. Do not distribute the
file to pool runners.
Prefer a fine-grained personal access token (PAT) over a classic PAT. Private
[run][runs] and [job][jobs] reads also require **Actions: read**. Registration
permission alone does not grant access to those endpoints.

GitHub's API also supports [App installation tokens][app], which expire after
one hour. Although wrq can parse `app_key_file`, `app_id` and `installation_id`,
those settings do not enable App authentication for these operations.
The workflow's `GITHUB_TOKEN` for `gate/main` is separate and cannot substitute
for the registration credential.

Store only the credential reference and a non-secret generation number in
reconciliation state. Rotation invalidates observations made under old credentials.
Keep PATs, App keys, installation tokens and JIT configurations out of tickets,
fixtures, traces, logs, job records and wrq API responses.

## Claim: verify the assignment, not the launch intent

[GitHub routing][routing] matches an online idle runner to `runs-on` labels and
any specified group. [Label matching][labels] requires the runner to have **all**
the requested labels; the runner may have extras. A smaller requested label set
can therefore match, including across priority/freeze flags or with default
sizing. GitHub documents one assignment per ephemeral runner, requeue if an
assigned job is not picked up within 60 seconds, and failure after more than 24
hours queued. It does **not** document the selection order among matching jobs,
an exact-label preference, or requeue after a job has begun. wrq's head-of-queue
rule determines what wrq admits, not what GitHub assigns.

**Production prerequisite:** establish a routing constraint that keeps every
possible claim eligible and within the retained grant, including late arrivals
and reruns, or prove a trusted before-execution check that denies nonconforming
claims before any workflow code or privileged setup runs. Validate this against
the repository's workflow access and actual policy, not a label alone.

A group restricted to selected workflows ([runner-group access][groups]) is a
candidate, not proof of actor eligibility. A post-start webhook, log line, socket
check alone or prompt kill is not prevention.

A policy reload that narrows eligibility must
fence and reconcile affected offers before activating the new policy, or use a
proved pre-execution check that enforces the current policy across the reload.
If no constraint or pre-execution check meets the guarantee, keep GitHub launch
disabled even if GitHub appears to assign jobs in FIFO order in a test.

The closest documented `task started`-style evidence is [workflow job REST][jobs]
job identity plus its `runner_id` and lifecycle status; use the attempt-specific
job list to bind the exact attempt and the run record for policy. GitHub also
documents `workflow_job` notifications for `queued`, `in_progress` and `completed`
([routing][routing], [webhook][hooks]). If used, authenticate the delivery, treat
it as a wake-up and verify against REST; `sender` alone does not authorize the
run. A runner diagnostic may help locate the actual job ID if its origin and
format are established; never use workflow stdout or a runner name as proof.
Do not assume there is an API to reverse-lookup the job by runner ID.

Correlate positive evidence to the saved numeric runner ID, repository, run,
attempt, job ID, SHA, and validated labels. Inspect actual queued and in-progress
jobs in the proved scope as needed, not just the intended job or queued-run feed.
Nonunique, mismatched or missing facts mean uncertain claim.

If the actual job
is eligible and fits, move the grant to its identity, not the originally intended
job; return that intended job to ordinary scheduling only on positive evidence
that it is still queued. Do not create a duplicate local attempt if it already
has a grant.

If the verified claim violates policy or exceeds the grant, stop
locally under the incident path, keep the reservation until stop is proved, and
disable launch for that scope; do not mark it as a successful admission.

Stage the ledger move, then apply limits to **live and future**
containers and check actual engine and quota-helper readback before returning
any excess CPU or memory. An acknowledged write is not proof; failed readback,
unsafe memory shrink or a ledger conflict keeps the original grant and retries
reconciliation. Do not relaunch because shrink failed. Persist the move and
settlement idempotently so restart cannot release the same capacity twice.

## Withdrawal and settlement

```mermaid
stateDiagram-v2
    [*] --> Reserved: admit compatible head
    Reserved --> Listening: issued ID saved and runner started
    Reserved --> Uncertain: create or start reply lost
    Reserved --> Withdrawn: positively no registration or local start
    Listening --> Claimed: positive runner and job correlation
    Listening --> Uncertain: deadline, disappearance or refusal
    Uncertain --> Claimed: recover a verified claim
    Claimed --> Uncertain: cut mid-job, outcome not known
    Uncertain --> Withdrawn: fenced locally and proved never claimed
    Claimed --> Settled: verified terminal outcome and local cleanup
    Uncertain --> Settled: recover terminal outcome or proved interrupted attempt
    Withdrawn --> [*]
    Settled --> [*]
```

An idle deadline initiates reconciliation; it does not authorize deletion.
First prevent the owned listener from accepting additional work and verify it
and its descendants are stopped and cannot restart the offer. Then require
positive evidence the registration never claimed work (or has an already
reconciled terminal claim).

A fresh `busy: false`, offline status, missing
log line, successful `DELETE`, timeout, `304`, pagination gap or lookup `404`
alone is not that evidence. The [runner DELETE][runners] API does not document an
atomic "delete only if never claimed" precondition. Never delete on ambiguous
evidence.

Delete only the saved owned registration at the original scope; don't
sweep by runner name or delete other runners. Treat disappearance as harmless
only when identity, credentials and the claim/cleanup case are already verified.

| Case | Action and outcome |
| --- | --- |
| Idle runner proven never claimed | Fence and verify stop, prove no claim, delete the registration if still present, clean owned resources and release the grant. No workflow failure: an eligible queued job may compete for admission again. |
| A runner is cut mid-job | Verify the local stop; look up the exact claimed job and attempt. Record the forge's verified terminal conclusion, or record an interrupted local attempt once interruption/requeue is positively established. Only admit again on fresh queued evidence and a fresh policy check; don't force a GitHub rerun, infer success from runner exit, or apply the 60-second unpicked rule to a started job. |
| Intended job taken elsewhere | Verify the other runner assignment or terminal result on the same job attempt. Do not settle that job as ours. If our registration took another job, reconcile that claim; if proved idle, withdraw; otherwise retain and investigate. |
| Policy refuses after registration | Do not enable the listener if it has not started; otherwise fence/stop the offer and reconcile concurrently possible claims. Delete only on the same verified idle or terminal path. Report the refusal, not a workflow failure. If workflow code ran despite policy, record an incident and disable that scope; this recovery path does not satisfy the launch prerequisite. |
| Lost registration/start response, stale credential, conflicting identity or no proof | Retain the reservation and ownership record. Recover by scope and saved identity, using the unique name only to locate candidates for verification; no blind POST retry, duplicate launch or speculative DELETE. Expose the blocker for operator reconciliation. |

Normally finish and clean the local attempt only after reconciling its forge
outcome with observed local termination. Missing forge evidence holds the
reservation; missing local stop evidence always prevents returning capacity.
After verified stop, release only through the idempotent withdrawal or settlement
transition above. Restore unresolved records on restart before admitting more
work in the affected claim set.

### API backoff is not queue evidence

Use authenticated conditional GETs and validated `Link` paging. Key
ETag/page state by scope, endpoint/query and authorization generation; a `304`
reuses only its validated cached representation (including paging links),
re-evaluated under the current accept list. No valid cache means no observation.
As [GitHub documents][best], a correctly authorized `304` does not count toward
the **primary** limit, not an exemption from secondary limits or a consistent
snapshot across endpoints. Reports keep last observations labeled stale during
partial or failed reads; stale data does not authorize launch, deletion or release.

Share the API pacing across poll, verification, registration and removal for
the same credential budget. Read `X-RateLimit-Remaining` and `X-RateLimit-Reset`;
at zero wait for reset, also honoring `Retry-After` if later. For secondary
limit `403`/`429`, honor `Retry-After`, otherwise follow reset if exhausted or
wait at least a minute and back off exponentially on repeat; stop and surface
persistent failure. Distinguish permission errors from throttling. Serialize
mutation requests and follow GitHub's recommendation to pause at least a second
between them.

[Published primary limits][rates] are generally 5,000/hour for
personal authenticated requests and at least 5,000/hour per App installation
(with scaling and Enterprise Cloud exceptions). Separately, [GitHub Actions
limits][actions-limits] cap self-hosted runner registrations at 1,500 per five
minutes per repository, organization or enterprise. Pace launches by registration
scope as well as by REST credential budget; changing credentials does not reset
that scope limit.

Healthy REST headers and a small sample of successful registrations do
not establish registration headroom, especially when others register in the same
scope. Back off on registration refusal without starting another listener. Don't
retry a possibly committed POST merely because a response failed, or treat a `422`
as proof of either throttling or idle state.

## Production binding and live views

Use the same named `[forges.<name>]` entry for launch, cancellation, recovery
and settlement. Persist that identity with the job and attempt. Never route
a recovered job through a different forge.

Before enabling launch, check **every automatic fallback**, including older
volume builds and the binary baked into the image. Parsing the named
`kind = "github"` table is not enough. Each fallback must preserve unresolved
launch records and held grants without duplicating work, or be prevented from
serving. Test startup failure with an unresolved registration and a held grant.

If a fallback cannot read the committed state safely, do not let it admit work,
discard records or return held capacity. For a deliberate rollback, stop new
admissions and reconcile outstanding attempts first.

Publish the decision from the
same observation used for admission, including changes after reload or `304`.
Queue shows each observed waiting or refused GitHub job with the named forge,
run link, attempt, actor/event/branch, requested size when valid, and reason
(e.g. refused actor, blocked compatible head, insufficient room, unproved routing,
or rate limit). A refused row is diagnostic, not an admitted job or an ended
failure.

Hosts shows the named forge's observation freshness, waiting/refused
counts and blockers for that host, with held capacity and unresolved claim status
separate from ordinary queued demand. If hosts differ in policy, show per-host
reasons without implying a global refusal on the strength of one host. Keep
`wrq github check` read-only and consistent with the policy reasons.

## Validating a registration scope

Use a disposable repository, isolated capacity and harmless workflows. Record
statuses, ordering and sanitized diagnostics. Revoke temporary credentials
afterward. Repeated observations alone cannot establish a routing guarantee.

- **Label matching.** Queue exact matches in both orders, a subset requesting
  only `wrq-ci` and a nonmatch. Repeat with a competing runner and a rerun.
  Compare configured and effective labels and groups. If the set of possible
  claims exceeds the reservation or includes refused jobs, do not launch.
- **Late arrivals.** Test a refused actor before startup and while the listener
  is idle. Include reruns, forks and policy reloads. Observe workspace,
  credential and service setup with an allowed control. A missing first-step
  log line does not prove that the refused workflow never began setup.
- **Identity.** Compare trusted runner diagnostics and authenticated webhook
  events with the run and attempt-specific jobs before assignment, at start
  and after completion. Delay or drop a webhook and query after deregistration.
  If attribution is uncertain, retain the grant.
- **Withdrawal.** Stop before connecting, during assignment, after a pickup
  delay of more than 60 seconds and during a job. Compare the runner's state
  with job events and conclusions. Keep the reservation whenever an idle
  listener cannot be distinguished from an in-flight claim.
- **Bootstrap.** Check the configured credential and group, single-use startup,
  cap enforcement, quota readback and filtered job and service container setup.
  Verify removal without exposing the JIT configuration.
- **Pacing.** Sample serialized registration and deletion and conditional GETs.
  Capture only status and rate headers. Simulate lost responses and throttling
  rather than exhausting live limits. Slow or disable launches if the budget
  cannot support safe reconciliation.

[release]: https://github.com/actions/runner/releases
[once]: https://github.com/actions/runner/blob/main/src/Runner.Listener/Runner.cs
[configure]: https://github.com/actions/runner/blob/main/src/Runner.Listener/Configuration/ConfigurationManager.cs
[group-api]: https://docs.github.com/en/rest/actions/self-hosted-runner-groups
[repo-jit]: https://docs.github.com/en/rest/actions/self-hosted-runners#create-configuration-for-a-just-in-time-runner-for-a-repository
[org-jit]: https://docs.github.com/en/rest/actions/self-hosted-runners#create-configuration-for-a-just-in-time-runner-for-an-organization
[runners]: https://docs.github.com/en/rest/actions/self-hosted-runners
[runs]: https://docs.github.com/en/rest/actions/workflow-runs#get-a-workflow-run
[jobs]: https://docs.github.com/en/rest/actions/workflow-jobs#get-a-job-for-a-workflow-run
[app]: https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-an-installation-access-token-for-a-github-app
[routing]: https://docs.github.com/en/actions/reference/runners/self-hosted-runners#routing-precedence-for-self-hosted-runners
[jit-start]: https://docs.github.com/en/actions/reference/security/secure-use#using-just-in-time-runners
[labels]: https://docs.github.com/en/actions/how-tos/write-workflows/choose-where-workflows-run/choose-the-runner-for-a-job#choosing-self-hosted-runners
[groups]: https://docs.github.com/en/actions/how-tos/manage-runners/self-hosted-runners/manage-access
[hooks]: https://docs.github.com/en/webhooks/webhook-events-and-payloads#workflow_job
[best]: https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api
[rates]: https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api
[actions-limits]: https://docs.github.com/en/actions/reference/limits
