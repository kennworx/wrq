## ADDED Requirements

### Requirement: Authenticated peer link to allowlisted mgrs only
A coordinator SHALL establish and accept mgr-to-mgr peer connections over iroh on the versioned ALPN `wrq/peer/1`, using each site's mgr identity (`iroh-base` key) as its iroh endpoint id with a configurable relay (default public relays or a self-hosted relay URL), and only with counterparties whose authenticated mgr identity appears in the local peer allowlist.

#### Scenario: Reject an unallowlisted peer
- **WHEN** a remote coordinator connects with an authenticated mgr identity absent from the local peer allowlist
- **THEN** the coordinator refuses the connection before decoding any peer RPC

#### Scenario: Reject an incompatible ALPN
- **WHEN** a peer connects without negotiating ALPN `wrq/peer/1`
- **THEN** the connection is refused before decoding any request body

### Requirement: Owner-pushed peer queue sync, staleness, and policy exchange
Each allowlisted peer SHALL exchange read-only `policy` on connect and reconnect (returning only coarse kinds, platforms, ceilings, and whether forge or privileged jobs are taken, with no accept lists or details of other peers), and the owner site SHALL proactively push (`queue_sync`, with no long-poll) a filtered queue snapshot on every connect/reconnect reconciliation followed by incremental deltas and periodic freshness heartbeats for stealable waiting jobs that have waited at least `peer_after_secs`, pass the owner's v1 leave policy (self-sufficient container jobs carrying all required files including Compose and Dockerfiles in the job archive, excluding privileged services and jobs requiring host-local outputs, scratch, or the tools volume, and excluding any peer that has reached `max_steal_failures_per_peer` — default `1` — for that job), and match the peer's `policy` filter, with each entry carrying an opaque per-peer `entry_id`, display metadata (`project` as canonical forge URL + full project path, e.g. `https://github.com/martynovs/wrq`, falling back to local project name when no remote exists; `job_name`; optional `branch`), `kind`, `platform`, `cpus`, `memory_mib`, `timeout_secs`, and coarse wait age. If a receiver receives no `queue_sync` push or heartbeat from an owner for `peer_queue_stale_secs` (default 30 s), detects a sequence gap, or sees the link drop, it SHALL mark that owner's cached peer queue stale and exclude it from stealing decisions until a fresh snapshot arrives on resync or reconnect reconciliation.

#### Scenario: Filter and leave policy exclude unsupported entries
- **WHEN** a peer's `policy` declares support only for `container` jobs on `linux/amd64` up to 4 CPUs and 8192 MiB
- **THEN** the owner site omits `tla`, `quint`, privileged jobs, jobs requiring local outputs, scratch, or the tools volume, other platforms, and larger jobs from `queue_sync` pushes to that peer

#### Scenario: Policy and queue entries carry only allowed display and resource metadata
- **WHEN** the owner site serves `policy` or pushes a `queue_sync` snapshot or delta
- **THEN** `policy` returns only coarse per-caller summaries and every queue entry contains only its opaque per-peer `entry_id`, `project`, `job_name`, optional `branch`, `kind`, `platform`, `cpus`, `memory_mib`, `timeout_secs`, and coarse wait age
- **AND** no local worktree paths, owner labels, private keys, tokens, raw logs, hostnames, host breakdowns, accept lists, or details of other peers cross the wire

#### Scenario: Local start pushes removal delta to peers
- **WHEN** a local host frees up and starts a waiting job before any peer claim is granted
- **THEN** the owner site pushes a removal delta for that entry to every allowlisted peer

#### Scenario: Silent owner's cached queue goes stale and is ignored until reconnect snapshot
- **WHEN** an owner site stops pushing `queue_sync` deltas or heartbeats for longer than `peer_queue_stale_secs`
- **THEN** the stealing site marks that peer's cached queue stale and excludes its entries from stealing decisions
- **AND** upon reconnect reconciliation, the owner pushes a fresh snapshot that restores freshness

### Requirement: Verified archive and log blob transfer
Peer job input archives and bounded final job log blobs SHALL travel outside the 16 MiB RPC channel over a separate content-addressed blob transfer that authorizes input archive fetches only for the authenticated executor of a live accepted offer, authorizes final job log blob fetches only for the authenticated owner of that finished attempt, and verifies the full content hash and size cap before unpacking or storing.

#### Scenario: Refuse hash mismatch or unauthorized fetch
- **WHEN** an input archive or final job log blob transfer fails content-hash verification, exceeds the configured size cap, or is requested by a peer without matching live-offer executor or finished-attempt owner authorization
- **THEN** the transfer is refused and the attempt does not start or settle from it

### Requirement: Steal placeholder reserves capacity first
Each stealing site SHALL decide locally from its fresh (non-stale) cached peer queues which fitting remote jobs to take, ranking fitting entries by its configured `[steal_priority]` table keyed by canonical `project` URL (forge URL + full project path; higher numeric priority first, default `0`) and picking in random order within the same priority tier to avoid choke points. Before sending a steal claim, it SHALL verify that no waiting local job needs the selected eligible local host's capacity (respecting queued local jobs and any active CPU reservation), then reserve the entry's CPUs and MiB on that host's ledger as a durable steal placeholder that tracks the steal's stages (`reserved`, `claimed`, `accepted`, `fetching`, `running`, `finished`, `released`), displays `project`, `job_name`, and optional `branch` in the local queue and web UI, respects `steal_max_cpus` and `steal_max_timeout_secs`, protects the reservation from local overcommit, holds the reservation on accepted attempts until container stop and cleanup are confirmed, and releases unaccepted placeholders on refusal, claim timeout (`steal_claim_timeout_secs`, default 30 s), cancellation, or coordinator restart.

#### Scenario: Reserve capacity before claiming by project priority and random tie-breaking
- **WHEN** a stealing site has multiple fitting entries across fresh (non-stale) peer queues and an eligible local host has idle room with no waiting local job needing that room, within `steal_max_cpus` and `steal_max_timeout_secs`
- **THEN** it selects among the highest `[steal_priority]` project tier in random order and durably records a `reserved` steal placeholder on that host's ledger before sending `claim`
- **AND** local admission treats those reserved CPUs and MiB as unavailable until the placeholder finishes after confirmed cleanup or is released

#### Scenario: Waiting local job blocks stealing
- **WHEN** a local job is waiting for capacity on a local host (including a larger job holding a CPU reservation)
- **THEN** the stealing site does not create a steal placeholder or send a claim for that host's room

#### Scenario: Release placeholder on refusal or claim timeout
- **WHEN** a `claim` is refused or no matching `Offer` arrives within `steal_claim_timeout_secs`
- **THEN** the stealing site transitions the placeholder to `released` and frees the reserved host CPUs and MiB

#### Scenario: Enforce stealing limits
- **WHEN** stealing an entry would exceed `steal_max_cpus` across live placeholders or the entry's timeout cap exceeds `steal_max_timeout_secs`
- **THEN** the stealing site does not create a placeholder or send a claim for that entry

### Requirement: Single claim grant
The owner site SHALL grant at most one `claim` per peer queue entry, refusing competing claims with a bounded reason (`taken`, `started`, `expired`, or `policy`), and the stealing site SHALL refuse any unsolicited `Offer` that does not match a live placeholder claim.

#### Scenario: Two peers race to claim one entry
- **WHEN** two allowlisted peers concurrently send `claim` for the same entry id
- **THEN** the owner site grants at most one claim and sends an `Offer` carrying that claim id only to the winner
- **AND** the losing claim is refused with bounded reason `taken`

#### Scenario: Unsolicited offer without a live claim is refused
- **WHEN** a peer receives an `Offer` carrying no live local placeholder claim id
- **THEN** it refuses the offer without admitting or starting the attempt

### Requirement: Trusted executor intake for container jobs
For container jobs initiated from a live steal placeholder claim, a peer coordinator SHALL handle `Offer`, `Renew`, `Status`, and `Cancel` under `docs/peer-contract.md`, journaling grants (at most 60 s ahead and bounded by job timeout), refusing conflicting immutable offer facts under the same attempt and lease IDs, returning `decision_grant` on definitive refusal, preserving local-job priority, requiring executing hosts to meet the 5 s clock error bound and 5 s expiry-stop bound, fencing terminal or expired attempts across restarts, retaining the placeholder reservation until stop and cleanup are confirmed on completion, expiry, or cancel, durably retaining finished pre-expiry full completion results (outcome, exit code, and bounded final job log blob) across disconnects and initiating `complete` delivery on completion or reconnect until the owner replies `accepted` or `rejected` (or retention expires), and sanitizing `Reply::Failed` to exact `Failure::Transport("peer call failed")` without leaking diagnostics.

#### Scenario: Expired lease or host outside clock bounds cannot start or reopen
- **WHEN** an accepted peer attempt's grant deadline expires without timely renewal, or no eligible host can meet the 5 s clock and stop bounds
- **THEN** the executor fences further start, stops any running execution within 5 s, holds the placeholder reservation until stop is confirmed, and refuses subsequent `Offer` or `Renew` attempts to reopen it
- **AND** any transport failure returned across the boundary is sanitized to `Failure::Transport("peer call failed")`

### Requirement: Origin spill order
When a waiting job cannot fit on local hosts within its configured wait (`peer_after_secs` for the peer stealing window, `scale_out_after_secs` for elastic hosts), the owner coordinator SHALL follow its configurable `spill_order` (default `["local", "peers", "elastic"]`: local hosts first, then stealing by allowlisted peer sites, then elastic hosts).

#### Scenario: Expose to peer stealing before paid cloud
- **WHEN** a waiting eligible container job exceeds `peer_after_secs` without fitting on local hosts
- **THEN** the owner site pushes it to matching allowlisted peers via `queue_sync` before counting it toward elastic scale-out

#### Scenario: Spill to elastic host when peers do not steal in time
- **WHEN** a waiting container job remains unstarted and unclaimed past `scale_out_after_secs`
- **THEN** the job counts toward unmet demand for an eligible elastic group

### Requirement: Stolen-job sync, timeout, and reconnect reconciliation on peer sites
The owner coordinator SHALL journal every issued grant (at most 60 s ahead, bounded by job timeout) before sending it, transition a claimed entry from `queued` to `offered` before sending `Offer` (preventing duplicate starts while an offer is unconfirmed), never offer the same attempt to multiple mgrs, renew live peer offers every 15 s (resending the full offer with refreshed grant before acceptance is confirmed), accept `acceptance` and `definitive refusal` (`decision_grant`) only when verified against the current attempt's issued grant before `deadline - 5 s`, mark an accepted stolen job as `stolen` (a working state) until full completion results (outcome, exit code, and verified bounded final job log blob) are transferred back and stored as if the job ran locally, return timed-out `offered` or `stolen` attempts on connectivity loss (90 s after the last issued grant deadline, with lost reports never shortening grace) to `queued` without requiring `rerun_on_loss = true` while incrementing that peer's per-job failure count (`max_steal_failures_per_peer`, default `1` — excluding that peer from re-stealing the job while keeping other healthy peers and the owner's own local and elastic hosts eligible), and handle `complete` pushed on reconnect by the result holder by atomically accepting pre-expiry results iff the job is still `queued` (not started on an own host, not `offered`/`stolen` by another peer, and not settled) and replying `rejected` otherwise.

#### Scenario: Stolen job sits in working state until full results and logs return
- **WHEN** a peer accepts a claimed job offer before `deadline - 5 s`, executes the self-sufficient job archive, and pushes `complete` with attempt id, held grant, outcome, exit code, and log blob hash
- **THEN** the owner verifies the grant, fetches and verifies the bounded log blob, stores the full job outcome and logs as if the job ran locally, settles the job as `finished`, and replies `accepted`

#### Scenario: Connectivity loss times out attempt, blocks failed peer, and keeps job eligible elsewhere
- **WHEN** connectivity to peer A is lost during `offered` or `stolen` and 90 s elapse after the last issued grant deadline (regardless of any informational lost report)
- **THEN** the owner increments peer A's failure count for the job and returns the job to `queued` while retaining the timed-out attempt id for late-result matching
- **AND** once peer A reaches `max_steal_failures_per_peer` (default `1`), peer A is excluded from stealing that job while healthy peers and the owner's local and elastic hosts remain eligible

#### Scenario: Reconnecting result holder pushes late pre-expiry results while still queued
- **WHEN** peer A reconnects and pushes `complete` for the timed-out attempt (from an execution that finished before lease expiry) while the job is still `queued` (unstarted and unclaimed)
- **THEN** the owner fetches the verified log blob, atomically stores the full outcome and logs, settles the job as `finished`, removes it from the queue, and replies `accepted`

#### Scenario: Reconnecting result holder is rejected after own start or another peer claim
- **WHEN** peer A reconnects and pushes `complete` for the timed-out attempt after the owner has started the job on a local or elastic host, granted a claim to another peer, or settled the job
- **THEN** the owner replies `rejected` and drops the late results without double settlement

#### Scenario: Late acceptance or definitive refusal past deadline minus 5 s is ignored
- **WHEN** an `acceptance` or `definitive refusal` (`decision_grant`) arrives at or after its verified grant's `deadline - 5 s`
- **THEN** the owner ignores the late reply and does not transition the attempt from it

### Requirement: Restricted peer intake cutover
In slice P6, a receiving coordinator SHALL support a one-way per-receiver cutover to restricted guest intake and sandboxed hosts per `docs/guest-job-sandbox.md` after draining ordinary peer attempts.

#### Scenario: Post-cutover receiver refuses ordinary peer offers
- **WHEN** a receiver has cut over to restricted intake and receives a peer offer that does not satisfy the restricted form
- **THEN** the receiver refuses the offer and never falls back to the ordinary peer path

### Requirement: Model checks on peer sites
In slice P7, peer work stealing SHALL support `tla` and `quint` jobs by pinning their checkpoints to the stealing site's executing host and routing resumes back to that site without migrating unported checkpoints across sites.

#### Scenario: Resume routes back to executing peer
- **WHEN** a paused `tla` or `quint` job whose checkpoint lives on a peer site is resumed
- **THEN** the owner routes the resume attempt to that executing peer and refuses to place it on a different site
