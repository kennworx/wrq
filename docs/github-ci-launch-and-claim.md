# GitHub CI: launch and claim

Design for step 4 of,
resolving. No launch is enabled
by this document. The owner-authorized spike
must establish the launch prerequisites below. Until then, GitHub discovery is read-only.

## Launch: admit first, then register

Reuse the [Gitea spike](gitea-ci-spike.md) and
[!1581](https://git.pve.local/sergey/wrq/pulls/1581) for the head-of-queue rule,
capacity-one runner with a retained reservation, and verify-and-reattribute. Do not
reuse Gitea's ordering assumptions, daemon log format or withdrawal protocol.

1. Keep's attempt-specific
   discovery and read-only `wrq github check`. Identify work by named forge,
   repository ID, run ID, run attempt and job ID, not workflow title or commit
   alone. The run/job lists are separate reads; even a successful paginated listing
   is advisory for withdrawal and is not an exhaustive routing inventory.
2. Use's single
   `launch_eligibility` decision before reserving capacity, recheck before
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
5. Offer exactly the admitted job's validated custom labels from `wrq-ci`,
   `cpu-N`, `mem-N`, `priority-low`, `freeze-ready`, with the job's numbers and
   optional flags, never a union of candidates or an extra per-job label. The
   current [Main gate](../.github/workflows/gate-main.yml) requests `wrq-ci`,
   `cpu-4`, `mem-8`, `priority-low`: don't add `freeze-ready` or freeze it by
   default. `priority-low` and `freeze-ready` are wrq policy, not GitHub ordering
   or pause controls. Verify the effective label set in the spike; the API
   describes the input as *custom* labels, not a guarantee about built-in labels.
6. Create **one** just-in-time registration and use its configuration once in a
   fresh, capacity-one GitHub Actions runner container. GitHub [documents][jit-start]
   starting `run.sh` with `--jitconfig` and automatic removal after at most one
   job. The isolated bootstrap must keep that argument out of container metadata
   and other jobs' process views. Reuse the filtered CI
   Docker socket, quotas, scoped volumes, network and owned-object cleanup;
   no raw host Docker socket, privileged escape, or coordinator credentials
   in the runner or its workflow containers. Enforce the retained grant on the
   runner and its job containers from first start. Treat the JIT configuration
   as a secret: deliver it only to the isolated bootstrap through a transient
   protected channel, not a persisted Compose declaration, inspectable command
   or environment, or saved attempt. Bootstrap transport is a spike acceptance
   condition, not an assumed property of the official image.

```mermaid
sequenceDiagram
    participant G as GitHub Actions
    participant C as Coordinator / named forge
    participant L as Host ledger
    participant R as Isolated JIT runner (NEW)
    C->>G: Discover queued runs and exact-attempt jobs
    C->>C: Accept list, compatible head and routing proof (changed)
    C->>L: Admit and retain the pre-claim grant (NEW for GitHub)
    C->>G: Create one JIT configuration (NEW)
    G-->>C: Runner ID and private bootstrap configuration
    C->>R: Start with filtered Docker socket and retained limits (NEW)
    G->>R: Assign a matching job, not necessarily the intended job
    R-->>C: Trusted runner observation (if available)
    C->>G: Verify actual job, run attempt and runner identity (NEW)
    C->>R: Apply and confirm verified limits (NEW for GitHub)
    C->>L: Reattribute grant and release only confirmed excess
```

### Registration scope and credential references

Prefer the repository endpoint for the first rollout. Scope is part of the
registration identity, including when reading or deleting the registration.

| Scope | JIT request | GitHub App installation token or fine-grained PAT | Classic PAT from an administrator |
| --- | --- | --- | --- |
| [Repository][repo-jit] | `POST /repos/{owner}/{repo}/actions/runners/generate-jitconfig` | Repository **Administration: write** on the target repository | `repo`; repository admin |
| [Organization][org-jit] | `POST /orgs/{org}/actions/runners/generate-jitconfig` | Organization **Self-hosted runners: write** | `admin:org`; organization admin (endpoint docs also require `repo` for a private repository) |

Both endpoints require `name`, `runner_group_id` and `labels`, accept optional
`work_folder`, and return `201` with the runner record and `encoded_jit_config`.
Neither takes a job ID, attempt, actor, branch or commit as a routing constraint.
Take the group ID from the owner-approved scope, not a guessed default. Use the
corresponding GET and DELETE by numeric runner ID from the same
[runner REST documentation][runners]. Org launch is not part of the first rollout:
it would also need an inventory and policy covering every repository/workflow
that can use the group, not just the repositories this coordinator polls.

Prefer an App installed only where needed. The owner provides the repository,
visibility, runner group and routing controls, and either an approved installation
with its App and installation IDs and protected key file, or an admin's approved
PAT through a protected token file. Give the App or fine-grained PAT **Actions:
read** for private workflow run/job reads ([runs][runs], [jobs][jobs]); registration
permission alone is not the poll permission. [Installation tokens][app] are
minted on the coordinator and expire after one hour. The documented App support
is explicit; proving it on the owner's target is not the same as assuming that
installation and organization policy permit it. Prefer the fine-grained PAT over
a classic PAT if a PAT is needed. Organization access, Actions enablement,
outside collaborator approvals and fork workflow settings are owner decisions.
They are not a substitute for the wrq accept list or the routing prerequisite.

The named reference is the chosen `[forges.<name>]` table's absolute `token_file`,
or its `app_key_file` with `app_id` and `installation_id`. Resolve it only on the
coordinator in production; use a coordinator-readable mode-0600 file and retain
only the reference and a non-secret credential generation in reconciliation
state. Don't publish the PAT, App key, installation token or JIT configuration
in a ticket, fixture, trace, log, job record or API response from wrq. Rotation
invalidates in-flight observations made under the old credentials. The workflow's
`GITHUB_TOKEN` for `gate/main` is separate and cannot substitute for the
registration credential. `wrq github check` supports explicit `repositories` and
`organization` discovery with `token_file`, not GitHub App authentication.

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
owner-controlled scope/workflow access and the actual policy, not a label alone.
A group restricted to selected workflows ([runner-group access][groups]) is a
candidate, not proof of actor eligibility. A post-start webhook, log line, socket
check alone or prompt kill is not prevention. A policy reload that narrows eligibility must
fence and reconcile affected offers before activating the new policy, or use a
proved pre-execution check that enforces the current policy across the reload.
If no constraint or pre-execution check meets the guarantee, keep GitHub launch
disabled even if matching appears FIFO on the spike; any required workflow or
routing redesign is a separate decision.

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
Nonunique, mismatched or missing facts mean uncertain claim. If the actual job
is eligible and fits, move the grant to its identity, not the originally intended
job; return that intended job to ordinary scheduling only on positive evidence
that it is still queued. Do not create a duplicate local attempt if it already
has a grant. If the verified claim violates policy or exceeds the grant, stop
locally under the incident path, keep the reservation until stop is proved, and
disable launch for that scope; do not mark it as a successful admission.

As in !1581, stage the ledger move, then apply limits to **live and future**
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
reconciled terminal claim). A fresh `busy: false`, offline status, missing
log line, successful `DELETE`, timeout, `304`, pagination gap or lookup `404`
alone is not that evidence. The [runner DELETE][runners] API does not document an
atomic "delete only if never claimed" precondition. Never delete on ambiguous
evidence. Delete only the saved owned registration at the original scope; don't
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

Reuse 's authenticated conditional GETs and validated `Link` paging. Key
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
between them. [Published primary limits][rates] are generally 5,000/hour for
personal authenticated requests and at least 5,000/hour per App installation
(with scaling and Enterprise Cloud exceptions). Separately, [GitHub Actions
limits][actions-limits] cap self-hosted runner registrations at 1,500 per five
minutes per repository, organization or enterprise. Pace launches by registration
scope as well as by REST credential budget; changing credentials does not reset
that scope limit. Healthy REST headers and a bounded successful spike sample do
not establish registration headroom, especially when others register in the same
scope. Back off on registration refusal without starting another listener. Don't
retry a possibly committed POST merely because a response failed, or treat a `422`
as proof of either throttling or idle state.

## Production binding and live views

Bind GitHub only by named forge selection through `ForgeAdapter`, `CiPoller`
and the matching `ForgeLifecycle`. Keep forge identity in `Provisioned.metadata`
and durable job/attempt records; select the same binding for launch, cancel,
recovery and settlement, never fall through to Forgejo. Leave existing Forgejo
behavior unchanged and Gitea reconciliation out of production. No new top-level
`host.toml` key. Any required group selection belongs under `[forges.<name>]`.

```mermaid
flowchart LR
    cfg[Named forge selection] --> poll[GitHub poll and accept decision]:::changed
    cfg --> lifecycle[GitHub lifecycle binding]:::new
    poll --> lifecycle
    poll --> views[Queue and Hosts projections]:::changed
    lifecycle --> ledger[Retained grant and claim reconciliation]:::changed
    fallback[Automatic fallback check, including baked binary]:::new --> ledger
    lifecycle --> runner[JIT bootstrap and filtered CI socket]:::new
    lifecycle --> views
    classDef new fill:#d4f4dd,stroke:#2a9d4a,color:
    classDef changed fill:#fff3c4,stroke:#d4a017,color:
```

Stage config parsing and durable status before opt-in launch. Deploy a baked
fallback that accepts the named `kind = "github"` table, its credential
references and any added per-forge settings. Check the other automatic candidates
as well. Parsing the config is not enough: before enabling launch, require **every
automatically reachable fallback**, older volume builds and the baked binary
included, to preserve unresolved launch records and held grants without duplicating
work, or to be blocked before serving. The launcher can pick a fallback without an
operator after a failed startup; the baked binary currently bypasses the volume
schema/pin checks. 4f must enforce the state check on that path too, from the
committed state, without relying on an incompatible binary to notice fields it
cannot read. If compatibility or the state cannot be proved, fail closed: do not
serve, admit, discard records or return held capacity. A stopped cutover with
reconciled attempts is for **deliberate rollback** only, not an automatic fallback
safeguard. Enable binding only after these checks and the owner-approved routing
proof. Do not edit production or example host files as part of this plan. An
unproved scope remains read-only.

Publish the decision from the
same observation used for admission, including changes after reload or `304`.
Queue shows each observed waiting or refused GitHub job with the named forge,
run link, attempt, actor/event/branch, requested size when valid, and reason
(e.g. refused actor, blocked compatible head, insufficient room, unproved routing,
or rate limit). A refused row is diagnostic, not an admitted job or an ended
failure. Hosts shows the named forge's observation freshness, waiting/refused
counts and blockers for that host, with held capacity and unresolved claim status
separate from ordinary queued demand. If hosts differ in policy, show per-host
reasons without implying a global refusal on the strength of one host. Keep
`wrq github check` read-only and consistent with the policy reasons.

## OPEN QUESTIONS

Run these only on the owner's disposable private repository with isolated capacity
and harmless workflows; revoke temporary credentials at the end. Record IDs,
statuses, ordering and sanitized diagnostics, not credentials. A repeated
observation is not a routing contract.

| Question | Experiment | Design under each answer |
| --- | --- | --- |
| Which job can claim, and what labels and group actually appear? | Queue two exact-label jobs in both orders, an earlier subset including `wrq-ci` alone, and a nonmatch. Repeat with a competing runner, a rerun, and the verified repository group; compare requested, configured and effective labels. | If job binding or enforced isolation is proved, admit the compatible head under it. If selection is unordered but the scope guarantees eligibility and bounded demand, use the maximum grant and verify/reassign. If extras or wider matching defeat that bound, or only an observed FIFO is available, leave launch off. |
| Can a late refused job start or begin setup? | Queue a harmless matching refused-actor run before listener startup and again while idle; include refused rerun and fork cases where settings permit. Also queue an accepted job, then reload policy to refuse it while its listener is idle and exercise the claim/reload race. For each case, capture trusted assignment or denial evidence and runner plus engine observations around workspace/credential setup and job/service container creation and start. Run an allowed control through the same instrumented path to show it observes setup and the first-step marker. | Require positive evidence that routing excluded the refused job, or that a trusted denial took effect **before** privileged setup or workflow code. No first-step marker alone is not proof. If setup can begin, evidence cannot establish the boundary, or policy reload leaves a claim window, leave launch off. |
| Which evidence proves claim and identity, including a rerun? | Compare trusted runner diagnostics, authenticated `workflow_job` lifecycle events, run REST metadata (`actor`, `triggering_actor`, head repository and branch, event), and attempt-specific jobs (`runner_id`, job ID, labels, SHA) before assignment, at start and after completion. Delay/drop a webhook and query after deregistration. | Use the verified REST correlation if it is timely and unambiguous; supplement with a proved trusted daemon ID or webhook wake-up if needed. If the exact attempt, actor, or actual runner cannot be verified, refuse or retain and report uncertainty; no attribution by name and no inferred absence. |
| Can withdrawal or interruption be proved? | Stop before connecting, race a stop against assignment, delay pickup past 60 seconds, and separately cut a started job. Compare runner status, job/events and terminal conclusion through cleanup, with and without a lost response. | Use verified never-claimed evidence plus a local stop fence, or verified terminal/interrupt evidence for settlement. If the observations cannot distinguish an idle runner from an in-flight claim, quarantine the record and grant; do not auto-delete or assume requeue. |
| Which credential and bootstrap work on the target? | Try a scoped App installation token and an administrator PAT independently for authorized reads, create, start once and remove; check the required group. Verify the isolated bootstrap, cap enforcement/readback and filtered job/service container setup with the pinned runner image without exposing JIT data. | Prefer the App if it works; otherwise use the approved PAT if proved. If neither works, group scope cannot be kept narrow, or bootstrap/limit isolation fails, keep launch disabled until corrected. |
| What can be observed about registration pacing and caching? | Take bounded samples of serialized create/remove and conditional run and job GETs while capturing only status and rate headers. Use fakes to exercise lost POST replies, REST throttling and a saturated registration scope with healthy REST headers. Do not exhaust either live limit. | Use validated ETags where present; otherwise do paced full reads. Honor REST backoff and pace registrations separately by scope. Neither healthy headers nor a small sample measures remaining registration headroom. If safe observation and reconciliation cannot fit the budget, slow or disable launches. |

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

## Implementation MRs for step 4

Target about 500 non-test changed lines or fewer per MR. Keep each green on fakes
and leave launch off until the final binding. All MRs build on;
 supplies the reference workload, not a new registration credential.

| MR | Change and acceptance boundary | Depends on |
| --- | --- | --- |
| 4a — JIT REST boundary | Repository scope, group validation, credential resolution for the proved token kind, create/get/delete contracts, redacted errors, shared rate guard and lost-reply tests. Add the OpenSpec change for step 4. No service binding. | credential and scope findings |
| 4b — Admit and start one | Compatible-head and overlap rules; durable launch identity, retained grant and owned bootstrap through the filtered socket. Fake late arrival, subset, refusal and crash/restart cases. No production listener. | 4a, routing and bootstrap proof |
| 4c — Verify and reattribute | Exact-attempt claim evidence, ledger move, confirmed quota shrink and conflict/readback regressions; retain grant on uncertainty. | 4b, !1581, evidence |
| 4d — Withdraw and settle | Stop fence, proof-driven deletion, cut-run outcomes, ambiguous evidence and recovery fixtures. | 4c, withdrawal findings |
| 4e — Live diagnostics | Queue and Hosts reasons and freshness; refusal across unchanged and changed polls, blocked heads and held reservations, no change to Forgejo views. | 4b–4d, |
| 4f — Bind by named forge | Startup/reload and lifecycle routing, staged fallback and default-off validation; end-to-end fake regression for the reference workload and no refused job launch. Force startup failure with an unresolved JIT registration and held grant; exercise automatic selection of both an older volume build and the baked image. Compatible fallback preserves the record and grant without a second launch; incompatible or unverified fallback never serves or frees the grant. Operator rollout only after the documented proofs. | 4a–4e, fallback readiness and owner-approved routing |
