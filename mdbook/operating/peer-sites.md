# Manager ↔ Manager (Peer Sites)

Two independent `wrq` sites (for example your lab and a friend's lab) can share spare capacity through **peer-site work stealing**. Each site keeps its own manager, runners, secrets, and local priority—local jobs always come first, and a peer only steals waiting jobs that the owner explicitly exposes.

## Transport and ALPNs

Manager-to-manager communication runs over **`iroh`** using the same manager Ed25519 identity (`[mgr] key_file`) and `[iroh] relay` setting as iroh runners, multiplexed across two dedicated ALPNs:

| ALPN | Purpose | Bounds & verification |
|---|---|---|
| `wrq/peer/1` | Bidirectional authenticated RPCs (`contracts/peer/main.tsp`, postcard/irpc) | 16 MiB max frame; mutual `EndpointId` allowlist check before decoding any frame |
| `wrq/peer-blob/1` | Content-addressed transfer of job input archives and bounded final log blobs | Defaults: 256 MiB archive cap, 16 MiB log cap; full `sha256:<hex>` verified into temp file before persisting or unpacking |

Both inbound and outbound connections verify the remote `EndpointId` against `[[peers]]` before reading any request header. Display names (`name = "friend-lab"`) are for UI/CLI readability only—authentication is strictly by Ed25519 public key.

## Configuring peer sites in `pool.toml`

Add `[mgr]`, `[iroh]`, spill/steal settings, and `[[peers]]` to `pool.toml` on **both** managers (exchanging each manager's public `EndpointId` out of band):

```toml
# Spill order for waiting jobs: local hosts first, then peer stealing, then elastic cloud VMs.
spill_order = ["local", "peers", "elastic"]

# How long a job waits locally before being pushed to peer queues (seconds).
peer_after_secs = 30
# Mark a peer's pushed queue stale if no sync/heartbeat arrives within this window.
peer_queue_stale_secs = 30
# Stop letting a peer re-steal the same job after N failed/timed-out attempts.
max_steal_failures_per_peer = 1

# Limits when THIS site steals jobs from peers:
steal_max_cpus = 8
steal_max_timeout_secs = 1800
steal_claim_timeout_secs = 30
peer_allow_model_checks = false

# Optional per-project steal priority (higher steals first; ties pick randomly):
[steal_priority]
"https://github.com/martynovs/wrq" = 10

[mgr]
key_file = "/var/lib/wrq/mgr.key"

[iroh]
# Use "default" for iroh public relays, or "https://relay.example.com" for a self-hosted relay.
relay = "default"

[[peers]]
name = "friend-lab"
id = "<peer-manager-64-hex-endpoint-id>"
max_cpus = 8
max_memory = "16GiB"
kinds = ["container"]

[peers.accept]
# Exact-match accept policy for jobs from this peer.
```

> **Relay note:** If you run a self-hosted iroh relay (`relay = "https://relay.example.com"`), configure the same relay URL on both managers. `wrq` attaches the configured relay URL to bare peer `EndpointAddr`s on dial so peers connect without external DNS.

## How the manager ↔ manager protocol works

### 1. Reconnect reconciliation and push-sync (`queue_sync`)

There is no long-poll. On every connect or reconnect, both sides reconcile:
1. Exchange read-only `policy` (coarse kinds, platforms, ceilings, and whether forge or privileged jobs are accepted—never accept lists or details of other peers).
2. The owner pushes a filtered `queue_sync` **snapshot** of stealable waiting jobs (self-sufficient container jobs waiting at least `peer_after_secs`, passing the leave policy, and matching the peer's `policy` filter).
3. Thereafter, the owner pushes incremental **deltas** (added/updated/removed `entry_id`s) and periodic freshness **heartbeats** over bidirectional streams returning `QueueSyncAck { applied_seq, needs_snapshot }`. Any sequence gap triggers an immediate snapshot resync; silence beyond `peer_queue_stale_secs` marks that peer queue stale and excludes it from stealing.
4. Any finished pre-expiry results held across a disconnect are pushed via `complete`.

### 2. Steal claim, offer, and blob transfer

1. When a peer site has spare local capacity, it selects a candidate from fresh peer queues (respecting `steal_priority`, `steal_max_cpus`, and `steal_max_timeout_secs`), reserves a local **steal placeholder** in its ledger, and sends `claim`.
2. The owner grants at most one claim per `entry_id` and sends an `offer` carrying an opaque attempt ID, lease ID, initial grant (at most **60 s** ahead), resource spec, and archive `sha256:<hex>` content hash—never raw archive bytes or credentials.
3. The executor accepts the offer, binds it to one local host, and fetches the archive over `wrq/peer-blob/1` (authorized strictly for the authenticated executor of that live `(attempt_id, content_hash)`), verifying the full SHA-256 digest before unpacking and running.

### 3. Leases, completion, and take-back

- The owner renews the lease every **15 s** (`renew`); before acceptance is confirmed, it resends the full immutable `offer` with a refreshed grant.
- Clock error and expiry stop enforcement are each bounded at **5 s** (`deadline - 5 s` fencing on acceptance, definitive refusals via `decision_grant`, and finished reports).
- When the stolen job ends, the executor pushes `complete` and transfers bounded final logs over `wrq/peer-blob/1` to the authenticated owner, which stores the outcome and logs as if the job ran locally.
- If connectivity drops and no definitive terminal evidence arrives, the owner waits **90 s after the last issued deadline**, then returns the job to `queued` (no `rerun_on_loss` opt-in needed) and increments `max_steal_failures_per_peer` for that peer so another peer or local/elastic host can run it.

## Privacy and error sanitization

Every `queue_sync` entry discloses only:
- opaque per-peer `entry_id`,
- canonical forge project URL (`https://github.com/martynovs/wrq`) or bare project name, `job_name`, optional `branch`,
- `kind`, `platform`, `cpus`, `memory_mib`, `timeout_secs`, and coarse `wait_secs`.

Local worktree paths, owner labels, private keys, tokens, hostnames, host breakdowns, accept lists, and other peers are **never** sent across `wrq/peer/1`. Transport and boundary errors are sanitized before serialization to the fixed wire error `Failure::Transport("peer call failed")`, keeping underlying diagnostics local.

#### `cluster.peer-steal`

Allowlisted peer sites exchange filtered queue snapshots and deltas without exposing local worktree paths, tokens, or hostnames, granting at most one steal claim per entry and returning sanitized completion results.
