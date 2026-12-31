# Manager ↔ Manager (Peer Sites)

Two independent `wrq` sites can exchange filtered views of waiting jobs. Each site keeps its own manager, runners and secrets. The live manager link synchronizes queues and tracks timeouts. The claim, execution and completion rules below describe the peer protocol, not an automatic transfer of every advertised job.

## Transport and ALPNs

Manager-to-manager communication runs over **`iroh`** using the same manager Ed25519 identity (`[mgr] key_file`) and `[iroh] relay` setting as iroh runners, multiplexed across two dedicated ALPNs:

| ALPN | Purpose | Bounds & verification |
|---|---|---|
| `wrq/peer/1` | Bidirectional authenticated RPCs (`contracts/peer/main.tsp`, postcard/irpc) | 16 MiB max frame; mutual `EndpointId` allowlist check before decoding any frame |
| `wrq/peer-blob/1` | Content-addressed transfer of job input archives and bounded final log blobs | Defaults: 256 MiB archive cap, 16 MiB log cap; full `sha256:<hex>` verified into temp file before persisting or unpacking |

#### `cluster.peer-auth`

Each manager checks the remote `EndpointId` against `[[peers]]` before processing peer requests. Neither a display name nor a key supplied in a message grants access.

#### `cluster.peer-framing`

The RPC link refuses an incompatible ALPN at connection time and rejects incoming and outgoing frames larger than 16 MiB.

#### `cluster.peer-transport`

A manager cannot start the peer runtime and an iroh runner hub together. Use LAN QUIC or Docker contexts for runners on a manager serving peers.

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

On connection the managers exchange read-only `policy` summaries: kinds, platforms, ceilings and whether they accept forge or privileged jobs. Owners push `queue_sync` messages rather than waiting for peers to poll.

#### `cluster.peer-filter`

The owner advertises only waiting jobs that meet `peer_after_secs`, its sharing rules and the recipient's policy. A queue hold suppresses all entries; pinned, held and host-local jobs stay private.

#### `cluster.peer-sync`

The owner sends a snapshot, followed by deltas for changed or removed entries and heartbeats when nothing changes. The receiver acknowledges the applied sequence and requests a new snapshot on a gap.

#### `cluster.peer-freshness`

A disconnected peer's queue or one silent beyond `peer_queue_stale_secs` is stale and cannot supply new steal candidates.

### 2. Steal claim, offer, and blob transfer

#### `cluster.peer-selection`

Waiting local work takes precedence. For spare capacity, the executor selects an eligible entry by `steal_priority` within `steal_max_cpus` and `steal_max_timeout_secs`, skipping entries it already holds.

#### `cluster.peer-placeholder`

The executor reserves local capacity before sending `claim`. A claim that times out without acceptance releases that capacity after `steal_claim_timeout_secs`.

#### `cluster.peer-steal`

The owner grants only one outstanding claim for a job, even when two peers ask under different entry IDs. A competing claim receives `Taken`.

The `offer` identifies the attempt, lease, resources and input archive by hash, not by archive bytes or download credentials.

#### `cluster.peer-offer`

The executor refuses unsolicited offers. Repeating an accepted offer with identical facts preserves its host binding; changing those facts under the same identity is a conflict.

#### `cluster.peer-blob-access`

Only the designated executor may fetch a live offer's archive and only the owner may fetch its final logs. Each request must match the authorized attempt and content hash.

#### `cluster.peer-blob-integrity`

Both ends enforce blob size limits. The receiver verifies the full SHA-256 digest before publishing a file and discards incomplete or mismatched transfers.

### 3. Leases, completion, and take-back

#### `cluster.peer-renewal`

The owner issues grants at most 60 seconds ahead and renews every 15 seconds. It resends the full offer until acceptance, then sends `renew`. Cancellation stops renewals.

#### `cluster.peer-decision`

The owner accepts an offer decision only before the issued grant's deadline minus five seconds. A refusal must identify the original `decision_grant` to settle the offer.

#### `cluster.peer-expiry`

At the five-second safety margin the executor can no longer record a successful finish under that grant. An expired attempt keeps its capacity until the executor confirms it stopped.

#### `cluster.peer-take-back`

Without a definitive outcome, the owner requeues the job 90 seconds after the last issued deadline, even for an unacknowledged offer. This does not require `rerun_on_loss`.

#### `cluster.peer-failures`

Each timeout counts against `max_steal_failures_per_peer` for that job. Reaching the limit excludes that peer, not other peers or the owner's hosts.

#### `cluster.peer-completion`

On reconnect, the owner accepts a retained pre-expiry result for the same attempt or a job still queued after take-back. It stores the outcome and final logs, but rejects a late result once the job starts locally or passes to another peer.

## Privacy and error sanitization

#### `cluster.peer-privacy`

Queue entries use opaque per-peer IDs and a project URL stripped of credentials or a bare project name. They exclude local paths, owner labels, tokens, hostnames, accept lists and other peers.

The remaining fields are `job_name`, optional `branch`, `kind`, `platform`, `cpus`, `memory_mib`, `timeout_secs` and coarse `wait_secs`. An executor authorized to fetch an archive can read its contents.

#### `cluster.peer-errors`

RPC failures expose only `Failure::Transport("peer call failed")` to the peer. The underlying diagnostics stay local.
