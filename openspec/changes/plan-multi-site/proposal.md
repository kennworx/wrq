## Why

One site has fixed CPU and memory capacity. Burst workloads queue behind long runs, friends want to share idle hardware across independent sites via work stealing without balances or accounting, and on-demand Google Cloud capacity should absorb overflow only when local and peer sites cannot absorb it.

## What Changes

Plan multi-site deployment as two independent tracks broken into ordered, independently shippable slices. This change plans only; each slice ships as its own later change.

- **Track E (Elastic hosts):** add the owner's cloud VMs as on-demand runners of the owner's existing site over iroh (not a separate site) behind one cloud provider interface, starting with Google Compute Engine (GCE).
  - **E1** Runner link over iroh (NAT traversal, runner endpoint identity plus runner token, configurable relay, coexisting with `--manager <IP>:9443`).
  - **E2** One cloud host by hand over iroh, documented in `docs/job-host-operator.md`, with measured cold start.
  - **E3** Runtime host enrollment binding runner endpoint identity to instance name via GCE instance identity JWT (provider-specific enrollment credential), surviving coordinator restart.
  - **E4** Drain before removal, preceded by the `models/elastic-scale-in` Quint model.
  - **E5** Pure demand and sizing policy in `wrq-core`, shown in dry-run mode in `wrq queue status` and the web UI.
  - **E6** Provider interface and GCE Managed Instance Group (MIG) implementation with resize, named delete, and restart reconciliation.
  - **E7** Spot preemption handled as fenced host loss and boot-time pullable image prefetch.
- **Track P (Peer sites):** connect independent coordinators (mgrs) over iroh using work stealing on top of the draft mgr-to-mgr lease contract, with no accounting or balances and local jobs always first.
  - **P0** Peer link spike over iroh (`policy` and one owner-pushed `queue_sync` snapshot round trip over ALPN `wrq/peer/1` across NAT, endpoint id equal to mgr identity, configurable relay; shares iroh endpoint code with E1).
  - **P1** Owner-pushed peer queue sync, read only: add `queue_sync` and remove `capacity` in `contracts/peer/main.tsp`; owners push filtered snapshots, deltas, and heartbeats carrying display metadata (`project`, `job_name`, `branch`) to allowlisted peers, receivers expire stale views and reconcile on reconnect, and `wrq hosts` / web UI display fresh peer queues.
  - **P2** Content-addressed archive and final log blob transfer verified by hash and authorized per direction.
  - **P3** Model the steal, reconnect reconciliation, and lease protocol: add `models/peer-steal` (Quint) covering stale peer views, priority-tiered random-order stealing, stolen-job timeout, per-peer failure cap, multi-peer re-steal, and late-result accept/reject races, and update `models/placement-lease/tla/PlacementLease.tla` for the contract lease.
  - **P4** Steal placeholder and executor intake: add `claim` and `complete`, pick fitting entries from fresh peer queues by configured per-project steal priority (random order within each priority tier), reserve capacity locally via durable steal placeholders (`steal_max_cpus`, `steal_max_timeout_secs`, 30 s claim timeout) showing project/job/branch in the local UI, execute self-sufficient job archives (including Compose/Docker builds), retain finished full job outcomes/logs across disconnect, and reconcile on reconnect.
  - **P5** Owner hand-over, stolen-job sync, and spill order: mark claimed jobs as stolen (working) until full outcomes and logs return, return timed-out steals to the queue (blocking the failed peer after `max_steal_failures_per_peer`, default 1, while allowing healthy peers and own local/elastic hosts), accept late pushed results only while unstarted/unclaimed (reject otherwise), and wire configurable spill order.
  - **P6** Restricted guest intake and sandbox per `docs/guest-job-sandbox.md` (later).
  - **P7** Model checks (`tla` and `quint`) on peers with checkpoint pinning to the stealing site (later).
- Define `Site`, `Elastic group`, `Elastic host`, `Host enrollment`, `Spill order`, `Runner endpoint identity`, `Peer queue`, `Steal claim`, and `Steal placeholder` in `GLOSSARY.md`.

## Not in this change

No Rust, TypeScript, TypeSpec, Dockerfile, Quadlet, or host configuration changes. No running peer service or cloud API calls.

## Owner decisions

1. **Transport:** iroh for every remote link: peer sites and remote/cloud runners (no inbound UDP ports). `noq` `--manager <IP>:9443` stays for local-network runners.
2. **Cloud instance details:** region/zone, machine type, and spot vs on-demand are configurable via the operator's GCE instance template and Managed Instance Group.
3. **Spending cap:** configurable per elastic group via `max_host_hours_per_day`.
4. **Elastic kinds:** default to container jobs only; model checks remain a later per-group opt-in.
5. **Spill order:** configurable in the pool file, defaulting to local hosts, then stealing by peer sites, then elastic hosts.
6. **Friends:** start on the trusted path; each friend runs their own mgr, configures their own hosts, and controls accepted kinds through their peer accept policy.
7. **No accounting:** no balances, credits, or quotas; each site shares idle time under its own limits.
8. **Work stealing, owner-pushed queue sync, and reconnect reconciliation:** owners push filtered queue snapshots, deltas, and freshness heartbeats (including canonical `project` as forge URL + full project path, e.g. `https://github.com/martynovs/wrq`, plus `job_name` and optional `branch` display metadata, while keeping local worktree paths, tokens, and hostnames private) to allowlisted peers (no long-poll); if an owner stops pushing, its cached view goes stale and is excluded from stealing decisions. Each reconnect starts with reconciliation (exchange `policy`/filter, push a fresh queue snapshot, and push any unacknowledged finished `complete` results). Stealing sites decide locally from fresh peer queues using configurable per-project steal priorities (picking in random order within the same priority tier to avoid choke points), reserving a local steal placeholder first and showing project/job/branch in the local UI. All stolen jobs are self-sufficient with required files (including Compose/Dockerfiles) in the job archive. On the owner site, the job is marked stolen (working) until full completion results (outcome, exit code, and bounded final job logs) are transferred back and stored as if the job ran locally. If connectivity is lost and the steal times out, the job returns to the queue (blocking the failed peer after `max_steal_failures_per_peer`, default 1, while keeping healthy peers and own local/elastic hosts eligible), and late pushed results are accepted iff the job is still queued (rejected otherwise).
9. **GCE enrollment identity:** elastic GCE VMs prove their project, zone, and instance name at enrollment using a short-lived Google-signed GCE instance identity JWT from the VM metadata server (zero static enrollment secrets baked into the instance template).
