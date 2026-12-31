## Design

Multi-site deployment splits into two separate boundaries: **Track E** adds the owner's paid cloud VMs directly into the owner's pool as elastic hosts, and **Track P** links independent friend sites through work stealing over the authenticated mgr-to-mgr contract. Both remote paths run over iroh (direct or via a configurable relay).

```mermaid
flowchart LR
    subgraph owner_site["Owner site"]
        coord["Coordinator (mgr)"]
        local["Local hosts (static pool)"]
        gce["Elastic group (GCE MIG hosts)"]
        coord --- local
    end
    iroh["iroh (direct or relay)"]
    subgraph friend_site["Peer site (friend)"]
        fmgr["Friend coordinator (mgr)"]
        fhosts["Friend hosts"]
        fmgr --- fhosts
    end
    coord <-->|"Runner link (endpoint id + token)"| iroh
    iroh <-->|"Cloud runners"| gce
    coord <-->|"Peer channel (wrq/peer/1, mgr identity)"| iroh
    iroh <-->|"Friend mgr"| fmgr
```

Both tracks share the existing pool architecture ([system design](../../../mdbook/reference/architecture.md#system-design), [`mdbook/operating/pool-operator.md`](../../../mdbook/operating/pool-operator.md), [`examples/job-host/wrq-runner.container`](../../../examples/job-host/wrq-runner.container), [`examples/mgr-host/wrq-coordinate.container`](../../../examples/mgr-host/wrq-coordinate.container)): today's static runners connect outbound to their coordinator over `noq` QUIC (`--manager <IP>:9443`, `--auth-token-file`), container jobs are unpinned, and `tla`/`quint` jobs pin to the host holding their checkpoint. Track E adds an iroh runner link (E1) alongside the existing IP path so remote and cloud runners traverse NAT without fixed IPs.

## Owner decisions

Recorded 2026-12-18:

1. **Transport is iroh for every remote link.** Both peer mgrs and remote/cloud runners connect over iroh because `noq` needs an open inbound UDP port on the coordinator, which is not acceptable for internet-wide links; iroh needs no inbound port (direct hole punching or a relay). `noq` (`--manager <IP>:9443`) stays for local-network runners. The coordinator already uses `iroh-base` keys for `wrq mgr id`.
2. **Cloud target is operator-configured.** Region/zone, machine type, and spot vs on-demand live in the operator's GCE instance template and Managed Instance Group referenced by `[[elastic]]`; wrq does not pick or create templates in v1.
3. **Spending cap is configurable.** Enforced per elastic group via `max_host_hours_per_day`.
4. **Elastic hosts default to container jobs only.** Model checks remain an optional later per-group opt-in.
5. **Spill order is configurable with a default.** Default order is local hosts, then stealing by peer sites, then elastic hosts (`spill_order = ["local", "peers", "elastic"]`).
6. **Friends start on the trusted path.** Each friend runs their own mgr and configures their own hosts and peer accept policy (`PoolAccept`); v1 peer intake handles container jobs (P4), with model checks on peers deferred to P7.
7. **No balances and no accounting.** No bilateral balances, credits, or quotas. Each site shares idle time under its own limits.
8. **Work stealing instead of origin push.** Each owner site pushes its filtered stealable queue (snapshot on connect/reconnect, incremental deltas, and freshness heartbeats; no long-poll) to each allowlisted peer, carrying display metadata (`project`, `job_name`, optional `branch`) so the stealing site can show remote jobs in its local UI and configure per-project stealing priorities (while still keeping local worktree paths, tokens, and hostnames private). If a peer stops pushing, its cached view becomes stale and is ignored by stealing decisions until a fresh snapshot arrives on reconnect reconciliation. Each stealing site picks fitting remote jobs from fresh peer views by configured per-project priority (random order within the same priority tier to avoid choke points), reserves capacity locally as a durable steal placeholder first, claims one entry, and tracks progress on that placeholder until completion. Jobs are self-sufficient: all required files (including Compose and Dockerfiles) travel in the job archive, so prepared/locally built images are not excluded. On the owner site, the job is marked stolen (in a working state) until full completion results (outcome, exit code, and bounded final job logs) transfer back and are stored as if the job ran locally. If connectivity is lost and the steal times out, the job returns to the queue: the timed-out peer is excluded from stealing that job once it hits `max_steal_failures_per_peer` (default `1`), while other healthy peers and the owner's local and elastic hosts remain eligible. On reconnect, the holder of finished results initiates delivery (`complete`) and the owner accepts them iff the job is still queued (unstarted and unclaimed), rejecting them otherwise.
9. **GCE enrollment via instance identity JWT.** Booting GCE elastic VMs prove their GCP project, zone, and instance name to the coordinator using a short-lived Google-signed GCE instance identity JWT from the VM metadata server, avoiding static enrollment secrets in the instance template.

## Decisions

1. **Two independent tracks.** Track E adds the owner's cloud VMs as on-demand runners (elastic hosts) of the owner's existing site over the iroh runner link — not a separate peer site — avoiding cross-owner sandboxing. Track P links friends' independent mgrs through the peer contract.
   - *Rejected:* running the owner's cloud as a separate peer site. That doubles coordinators and forces cloud capacity through cross-mgr protocols and archive transfers for hardware the owner already controls. Revisit only if a separate trust domain is later needed.
2. **wrq drives scaling; the cloud executes it.** The coordinator computes desired group size, grows a GCE Managed Instance Group with `instanceGroupManagers.resize`, and deletes specific drained instances with `instanceGroupManagers.deleteInstances`. Providers plug in behind one narrow interface (`list`, `create`, `delete`) so another cloud can be added later.
   - *Rejected:* GCE autoscaler on CPU or custom metrics. GCE picks which VM to terminate on scale-in and can kill running jobs or pinned checkpoints.
   - *Rejected:* GKE. wrq manages container cgroups, CPU ids, and direct container engine sockets on each host.
3. **iroh for both the runner link and the peer link.** Remote/cloud runners connect to the coordinator by its iroh endpoint id over a dedicated runner ALPN (`wrq/runner/1`, distinct from `wrq/peer/1`), authenticated by their stable runner endpoint identity (configured on static `[[hosts]]` entries in E1–E2 or bound at enrollment in E3) plus the existing runner token. Peer sites connect over ALPN `wrq/peer/1` with each site's iroh endpoint id equal to its mgr identity (`wrq mgr id`). Both paths traverse NAT and share the same iroh endpoint code and configurable relay setting (default public relays or a self-hosted relay URL). Local runners keep the existing `noq` QUIC `--manager <IP>:9443` path during rollout.
   - *Rejected:* a Tailscale or WireGuard overlay. It is extra infrastructure on every host and a second identity system.
   - *Rejected:* a public QUIC port with self-signed TLS. It needs an open inbound UDP port, has no NAT traversal, and is bound to an IP.
4. **Elastic hosts take container jobs only by default.** Pinned `tla` and `quint` checkpoints are lost when a VM is deleted or preempted. Allowing model checks is an explicit later per-group opt-in.
5. **Scale-in is drain-first.** The coordinator marks an elastic host draining, stopping new placements, and calls `delete` only after zero attempts, zero unsettled placements, and zero pinned checkpoints remain. Elastic VMs run `wrq-watchdog.container` (`wrq placement-expiry`) alongside `wrq-runner.container` so spot preemption is handled as fenced host loss (placement leases): only lease-eligible placements declaring `rerun_on_loss = true` create a fenced successor, while unleased placements and non-opted-in jobs end as `error: host lost`.
6. **Spill order: local hosts, then peer stealing window, then elastic hosts.** Local capacity runs first; jobs become stealable by allowlisted peers after `peer_after_secs`, and count toward paid elastic scale-out only after `scale_out_after_secs`. Configurable by the operator.
7. **Models before protocols.** A new Quint model `models/elastic-scale-in` (placement racing drain, delete, and preemption) must pass before implementing scale-in (E4). For Track P, P3 adds a Quint model `models/peer-steal` (peer queue staleness, claim races, placeholder reserve/timeout/release, local start racing claim, stolen-job timeout returning to queue with `max_steal_failures_per_peer`, healthy-peer re-steal, reconnect reconciliation where the result holder pushes and the owner accepts or rejects, and restarts) and updates `models/placement-lease/tla/PlacementLease.tla` (keeping `placement-lease.qnt` for local prepare/launch, per [`models/placement-lease/README.md`](../../../models/placement-lease/README.md)) to cover `mdbook/reference/peer-contract.md`'s full peer lease state machine (`Offer`, `Renew`, `Cancel`, `decision_grant`, and 5 s / 90 s bounds) before implementing P4.
8. **Work stealing with local placeholders and no accounting.** Idle stealing sites reserve local capacity first and claim work from owner-pushed peer queues; owner sites hand over accepted claims through the existing lease contract.
   - *Rejected:* origin push using `Capacity` hints. Hints go stale, cause refusals, and require capacity checks in the receiver's accept policy to protect local jobs.
   - *Rejected:* bilateral balances, credits, or quotas. The owner does not want accounting.

## Elastic hosts

### Proposed pool and group configuration

Top-level spill order, iroh settings, stealing limits, and each elastic group are declared in the coordinator's pool file:

```toml
spill_order = ["local", "peers", "elastic"]
peer_after_secs = 30
steal_max_cpus = 8
steal_max_timeout_secs = 1800
steal_claim_timeout_secs = 30
max_steal_failures_per_peer = 1
peer_queue_stale_secs = 30

[steal_priority]
# Optional per-project numeric priorities on the stealing site (higher preferred; default 0).
# Keys are canonical project URLs (forge URL + full project path).
# Ties within the same priority tier are picked in random order.
"https://github.com/martynovs/wrq" = 10

[iroh]
relay = "default" # or a self-hosted relay URL, e.g. "https://relay.example.com"
# Coordinator mgr key and runner endpoint keys are secret-mounted mode-0600 files.

[[elastic]]
name = "gcp-small"
provider = "gce"
project = "my-gcp-project"
zone = "europe-west4-a"
instance_group = "wrq-elastic-small" # machine type and spot/on-demand come from this MIG's instance template
platform = "linux/amd64"
host_template = "hosts/gcp-small.toml"
kinds = ["container"]
min_hosts = 0
max_hosts = 4
scale_out_after_secs = 60
idle_secs = 600
max_host_hours_per_day = 24
credentials_file = "/run/secrets/wrq-gcp-sa.json"
```

`host_template` is a standard `host.toml` template mounted on the coordinator; `platform` is declared on the elastic group because `host.toml` does not carry platform and a group at `min_hosts = 0` has no connected runner to report it. `max_host_hours_per_day` enforces the configurable daily spending cap; once reached, the coordinator refuses further scale-out until the daily window rolls over.

### Host enrollment

A booting GCE VM generates its own unique mode-0600 runner endpoint key in its local state volume on first boot (defining its runner endpoint identity, matching how `wrq mgr` initializes its key) and fetches a short-lived Google-signed instance identity JWT from the GCE metadata server (`audience` set to the coordinator's iroh endpoint id, `format=full`). On enrollment, the coordinator verifies the JWT signature against Google's public JWKS (cached) and checks `aud`, `exp`, `project_id`, `zone`, and `instance_name` against the `[[elastic]]` group, binds that unique runner endpoint identity to the instance name and `host_template`, and persists membership so a coordinator restart keeps tracking live elastic hosts without editing the static pool file. Non-GCE providers added later plug in their own enrollment verifier (or a shared secret token) behind the same enrollment interface.

### Draining state machine

```mermaid
stateDiagram-v2
    [*] --> requested
    requested --> booting: "provider create"
    booting --> enrolled: "valid enrollment credential"
    booting --> lost: "boot timeout"
    enrolled --> serving: "runner ready"
    enrolled --> lost: "preemption or host loss"
    serving --> draining: "idle_secs elapsed or cap shrink"
    serving --> lost: "preemption or host loss"
    draining --> serving: "cancelled drain (demand returned)"
    draining --> removable: "zero attempts, placements, checkpoints"
    draining --> lost: "preemption or host loss"
    removable --> deleted: "provider delete confirmed"
    lost --> deleted: "reconcile confirms instance gone"
    deleted --> [*]
```

### Unmet demand and cold start

Unmet demand counts waiting jobs older than `scale_out_after_secs` whose kind, platform, CPU, and memory requirements cannot fit on any current local or serving elastic host (a job exposed in a peer stealing window does not count toward elastic unmet demand until `scale_out_after_secs`). The pure sizing policy in `wrq-core` computes how many instances of `host_template` are needed, clamped by `min_hosts`, `max_hosts`, and `max_host_hours_per_day`.

Container images and the tools volume are host-local, so the first job on a fresh VM pays a cold-start penalty. Slice E2 measures actual cold start before adding optimization; if E2 shows cold start warrants it, slice E7 adds boot-time prefetch of configured pullable job images (such as the generic job image).

## Work stealing

```mermaid
sequenceDiagram
    participant S as Stealing site
    participant O as Owner site
    Note over S,O: reconnect reconcile: exchange policy/filter, push snapshot, reconcile pending results
    O->>S: queue_sync (snapshot / deltas + sequence)
    Note over S: pick fitting entry by project priority (random within tier); reserve placeholder
    S->>O: claim (entry id, placeholder id)
    O-->>S: claim granted
    O->>S: offer (claim id, grant)
    S-->>O: accepted (host id, grant)
    S->>O: fetch verified archive
    Note over S: run attempt
    O->>S: status (attempt, lease)
    S->>O: complete (attempt, grant, outcome, exit code, log blob hash)
    O->>S: fetch verified log blob
    O-->>S: completion accepted (or rejected if already started/settled)
    Note over S: placeholder finished after cleanup
```

### Peer queue (owner-pushed sync and staleness)

Each owner site is responsible for pushing a filtered view of its stealable waiting jobs to each allowlisted peer (there is no long-poll). On connect or reconnect, both sides run **reconciliation**:
1. Exchange `policy` (including each peer's supported kinds, platforms, and maximum CPUs and MiB ceilings, which defines the owner's filter for that peer).
2. The owner pushes a full `queue_sync` **snapshot** with a sequence number, replacing any stale cached view on the receiver.
3. Any site holding unacknowledged finished pre-expiry results pushes `complete` (owner replies `accepted` or `rejected`).

An entry becomes stealable when all three hold:
- it has waited at least `peer_after_secs`;
- the owner site's leave policy permits it (v1: container jobs only, no privileged services, and no job requiring host-local outputs, scratch, or the tools volume; jobs are self-sufficient with all required files, including Compose and Dockerfiles, in the job archive, so prepared/locally built images are allowed; a peer that has already reached `max_steal_failures_per_peer` — default `1` — for a job is excluded from seeing that job again);
- it fits the peer's declared `policy` filter.

Each entry carries an opaque per-peer `entry_id` (neither the local job id nor a content hash), display metadata (`project` as canonical forge URL + full project path, e.g. `https://github.com/martynovs/wrq`, falling back to the local project name only when no remote is configured; `job_name`; optional `branch`), `kind`, `platform`, `cpus`, `memory_mib`, `timeout_secs`, and coarse wait age. Local worktree paths, owner labels, private keys, tokens, hostnames, host breakdowns, accept lists, and details of other peers are never included.

After the initial snapshot, the owner pushes incremental `queue_sync` deltas (added, removed because started locally or cancelled, or claimed by another site) as changes occur, plus periodic freshness heartbeats while idle. If a peer receives no `queue_sync` push or heartbeat from an owner for `peer_queue_stale_secs` (configurable, default 30 s), detects a sequence gap, or sees the link drop, the receiver marks that owner's cached queue **stale** and excludes it from all stealing decisions until a fresh snapshot arrives (on resync or reconnect reconciliation). Slice P0 decides whether `queue_sync` rides over request/reply push RPCs or a unidirectional iroh/irpc push stream and records that decision in `mdbook/reference/peer-contract.md`.

If a local host frees up before a claim is granted, the owner site starts the job locally and pushes a removal delta to every peer. An entry exposed to peers does not count toward elastic unmet demand until `scale_out_after_secs`.

### Steal placeholder (stealing site)

Each stealing site decides locally from its own fresh (non-stale) cached peer queues which remote jobs it can take. It ranks fitting remote entries by its configured `[steal_priority]` table keyed by `project` (higher numeric priority first, default `0`); within the same priority tier, it picks in **random order** to avoid choke points where multiple idle sites race for the same head-of-queue job. Before sending a claim, it verifies that no waiting local job needs the selected eligible local host's capacity (respecting queued local jobs and any active CPU reservation), then reserves the entry's CPUs and MiB on that host's ledger as a durable **steal placeholder**. Local admission respects that reservation so local jobs cannot overcommit it. The local queue and web UI display it as a row (`stealing from <peer display name>: <project> / <job_name> (<branch>) · <kind, CPUs, MiB>`) with its current stage.

```mermaid
stateDiagram-v2
    [*] --> reserved
    reserved --> claimed: "claim sent"
    reserved --> released: "cancelled or restart before acceptance"
    claimed --> accepted: "offer accepted (lease live)"
    claimed --> released: "refused, claim timeout (30 s), cancel, or restart before acceptance"
    accepted --> fetching: "archive fetch started"
    accepted --> released: "stop confirmed after lease expiry or cancel"
    fetching --> running: "archive verified and admitted"
    fetching --> released: "archive failure, lease expiry, or cancel stop confirmed"
    running --> finished: "execution ended and cleanup confirmed"
    running --> released: "stop confirmed after lease expiry or cancel"
    finished --> [*]
    released --> [*]
```

Two stealing-site limits bound how much stolen work can delay later local jobs: `steal_max_cpus` (total CPUs held across all live placeholders) and `steal_max_timeout_secs` (maximum timeout cap of an entry the site will steal). Running stolen jobs are not preempted in v1; later local jobs wait behind them as behind any running job.

Any unsolicited `Offer` without a live placeholder claim is refused. A claim that receives no matching `Offer` within `steal_claim_timeout_secs` (proposed default 30 s, configurable) releases its placeholder. After acceptance, both normal completion (`finished`) and lease expiry or cancel (`released`) follow [`mdbook/reference/peer-contract.md`](../../../mdbook/reference/peer-contract.md): the placeholder retains its host ledger reservation until container stop and cleanup are confirmed, then releases it. For a `finished` attempt whose execution ended before its lease expired, the stealing site durably retains the full completion results (outcome, exit code, and bounded final job log blob) across disconnects and restarts and initiates delivery (`complete`) on completion or reconnect until the owner replies `accepted` or `rejected` (or retention expires), even after freeing the placeholder's host CPUs and MiB.

### Claim, hand-over, and stolen-job sync (owner site)

A stealing site calls `claim` naming the opaque entry id and its placeholder id. The owner site grants at most one claim per entry and refuses all competing claims with a bounded reason (`taken`, `started`, `expired`, or `policy`), upholding the contract rule that an attempt is never offered to more than one mgr.

After granting a claim, the owner site journals the first grant, transitions the job out of `queued` into `offered`, and sends a normal `Offer` carrying the claim id. Once accepted (verified against the current attempt's issued grant before `deadline - 5 s`), the job on the owner site is marked **stolen** (a working state, not queued) and stays in that state until full completion results (outcome, exit code, and bounded final job logs) are transferred back from the stealing site and stored in the owner's ledger as if the job ran locally. All required job files (including Compose and Dockerfiles) travel in the verified job archive so the stealing site executes the job self-sufficiently.

```mermaid
stateDiagram-v2
    [*] --> queued
    queued --> offered: "claim granted; grant journaled and offer sent"
    queued --> running_own: "admitted on own local or elastic host"
    queued --> finished: "reconnecting peer pushes pre-expiry results for prior timed-out attempt (accepted)"
    offered --> stolen: "offer accepted (before deadline - 5 s)"
    offered --> queued: "definitive refusal (decision_grant before deadline - 5 s)"
    offered --> queued: "unconfirmed offer timed out (90 s); record peer failure and keep attempt for late results"
    stolen --> finished: "full completion results + logs transferred back and stored"
    stolen --> queued: "connectivity lost; steal timed out (90 s); record peer failure and keep attempt for late results"
    running_own --> finished: "own attempt settles (any late peer results rejected)"
    finished --> [*]
```

If connectivity to the stealing site is lost and either an unconfirmed `offered` attempt or an accepted `stolen` attempt times out (90 s after the last issued grant deadline, with lost reports never shortening grace), the owner increments that peer's remote failure count for the job and returns the job to `queued` without requiring `rerun_on_loss = true`, retaining the timed-out attempt's identity for late-result reconciliation:
- **Per-peer failure cap:** once a peer reaches `max_steal_failures_per_peer` (default `1`) for a job, that peer is excluded from seeing or claiming that job again. Other healthy peers (below the cap) and the owner's own local and elastic hosts remain eligible to run it.
- **Reconnect reconciliation (holder initiates, receiver may reject):** when a stealing site holding unacknowledged pre-expiry completion results reconnects, it pushes `complete` (carrying the attempt id, held grant, outcome, exit code, and log blob hash). If the job is still `queued` (not yet started on an own host and not currently `offered`/`stolen` by another peer), the owner verifies the grant against the timed-out attempt, fetches and verifies the log blob, atomically stores the full outcome and logs as if the job ran locally, settles the job as `finished`, and replies `accepted`. If the job has already started on an own host (`running_own`), been claimed/offered to another peer (`offered`/`stolen`), or already settled (`finished`), the owner replies `rejected` and drops the late results so the job never double-settles.

This distributed sync — including unconfirmed offers, multi-peer re-steal after one peer fails, concurrent races between local/elastic/peer admission and pushed late results, stale peer queues, double-claim races, and restarts on either site — is modeled and checked in `models/peer-steal` (P3) before implementation. Otherwise the existing [`mdbook/reference/peer-contract.md`](../../../mdbook/reference/peer-contract.md) rules apply: journaled grants at most 60 s ahead bounded by job timeout, 15 s renewals (full-offer resend before confirmed acceptance), verified archive fetch, `Status`, `Cancel`, `decision_grant` on definitive refusal, `deadline - 5 s` fencing for acceptance and definitive refusal (`decision_grant`), `Failure::Transport("peer call failed")` sanitization, and 5 s clock/stop bounds.

### Planned contract changes (P1, P4, and P5; not in this change)

`contracts/peer/main.tsp` is still an unpublished draft. In P1, P4, and P5 it will be updated and regenerated with `just api` (operation positions follow operation-ID order):
- **P1:** add `queue_sync` (owner-pushed filtered snapshot, incremental deltas, and freshness heartbeats; no long-poll) and remove `capacity` (replaced by the stealing site's exact local free-room knowledge; `policy` remains and supplies each peer's filter).
- **P4:** add `claim` (entry id plus placeholder id, returning claim grant or bounded refusal), add `claim_id` to `Offer`, and add `complete` (stealing site pushes attempt id, held grant, terminal outcome, exit code, and content-addressed log blob hash; owner replies `accepted` or `rejected`).
- **P5:** amend `mdbook/reference/peer-contract.md`'s late-report, log-transfer, and retry rules for stolen jobs so (a) bounded final job logs travel back over the content-addressed blob channel for storage on the owner site as if run locally, (b) a timed-out steal returns to `queued` without requiring `rerun_on_loss = true` and increments that peer's per-job failure counter (`max_steal_failures_per_peer`, default `1`), and (c) on reconnect the result holder pushes `complete` and the owner accepts pre-expiry results iff the job is still `queued` (rejecting otherwise), while preserving `deadline - 5 s` fencing for acceptance and definitive refusal (`decision_grant`).
- **Disclosure amendment:** deliberately amend `mdbook/reference/peer-contract.md`'s disclosure rules to allow bounded peer queue entries (including `project`, `job_name`, and optional `branch` display metadata for local UI visibility and per-project stealing priority) and bounded final job log blobs returned only to the authenticated owner of that finished attempt; local worktree paths, owner labels, private keys, tokens, hostnames, host breakdowns, accept lists, and details of other peers remain forbidden.

## Peer sites

Track P combines the work stealing design above with the existing peer groundwork:

- **Wire contract and leases:** [`mdbook/reference/peer-contract.md`](../../../mdbook/reference/peer-contract.md) (`contracts/peer/main.tsp`, ALPN `wrq/peer/1`, 16 MiB message cap, separate verified archive transfer, lease grants and fencing).
- **Mgr identity and allowlist:** implemented by `configure-mgr-identity` (`wrq mgr id` using `iroh-base` keys, per-peer `PoolAccept`).
- **Restricted guest intake:** [`mdbook/reference/guest-job-sandbox.md`](../../../mdbook/reference/guest-job-sandbox.md) (slice P6; one-way cutover per receiver after the initial trusted-friend phase).

Local jobs always take precedence on local hardware. Friends start on the ordinary trusted path for container jobs (P4–P5); restricted intake (P6) and pinned model checks on peers (P7) follow as separate slices.

## Risks

- **Relay availability and trust:** default public iroh relays can observe connection metadata (endpoint ids and timing) though not encrypted payloads, and a public relay outage stalls hole-punching fallback. Making the relay URL configurable allows switching to a self-hosted relay when needed.
- **Key file protection and second factor:** coordinator mgr keys and runner endpoint keys must be stored as mode-0600 secret mounts (matching `configure-mgr-identity`) and excluded from snapshots and HTTP views. On the runner link, the existing runner token remains a second factor alongside the runner endpoint identity.
- **Runaway cloud spend:** mitigated by hard `max_hosts`, daily `max_host_hours_per_day` spending cap, dry-run observation (E5) before enabling a live provider (E6), and provider `list` reconciliation after coordinator restart to reap orphan VMs.
- **Stale host identity on VM replacement:** reusing an instance name across VM replacement could collide with an old host record. Binding host identity to instance name, runner endpoint identity, and runner instance id prevents stale routes from receiving placements.
- **Peer clock skew:** peers violating the 5 s clock error bound or 5 s expiry-stop bound can cause duplicate execution or premature refusal; hosts unable to meet the bounds are ineligible for peer intake.
- **Queue metadata disclosure:** peer queue entries carry only bounded resource fields plus display names (`project`, `job_name`, optional `branch`); local worktree paths, owner labels, private keys, tokens, raw logs (except bounded final job log blobs returned to the authenticated owner of a finished attempt), hostnames, host breakdowns, accept lists, and details of other peers must never cross the peer boundary. Slice P1 adds an explicit disclosure test before any claims or offers are enabled.
- **Sync traffic and staleness:** mitigated by per-peer filtering, incremental sequence deltas, periodic freshness heartbeats, and automatic staleness expiry (`peer_queue_stale_secs`) when an owner stops pushing.
- **Placeholder leaks:** a crashed or silent owner site could leave a placeholder holding local CPUs and MiB. Mitigated by `steal_claim_timeout_secs` (30 s default) and automatic release of unaccepted (`reserved`/`claimed`) placeholders on coordinator restart.
- **Double-claim races:** multiple peers claiming the same entry concurrently are serialized at the owner site, which grants at most one claim per entry.
- **Stolen work delaying local jobs:** because running stolen jobs are not preempted in v1, `steal_max_cpus` and `steal_max_timeout_secs` bound the maximum local capacity and duration a stealing site commits to peers.
