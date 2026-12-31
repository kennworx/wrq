# Draft mgr-to-mgr contract

This is a **draft** of the exchange protocol, not a guarantee of end-to-end remote execution.
See [Peer sites](../operating/peer-sites.md) for what the runtime and protocol tests cover.
`contracts/peer/main.tsp` is the contract. `just api` compiles it with the pinned emitter into the Rust types,
client and irpc protocol in `crates/wrq-api/src/generated/peer`. It generates no HTTP server.

## Transport, push-sync, and blob decisions (P0, P2)

- **Endpoint identity and relay:** Peer links run over `iroh` on ALPN `wrq/peer/1`, sharing
  endpoint construction with the iroh runner link (`wrq/runner/1`). Each manager's iroh
  endpoint ID is its mgr identity (`[mgr] key_file`, `iroh-base` key). Both inbound and
  outbound connections verify the counterparty's authenticated `EndpointId` against the local
  peer allowlist before decoding any RPC frame. Relay selection is configured under `[iroh]`:
  `relay = "default"` uses iroh's public relays for NAT traversal, or a self-hosted relay URL
  (`https://...`) may be specified (attached to bare peer `EndpointAddr`s on dial so self-hosted
  relays work without external DNS).
- **Push-RPC over bi-streams (chosen over unidirectional push-streams):** Owner-pushed
  `queue_sync` snapshots, deltas, and freshness heartbeats use bidirectional push-RPC streams
  returning `QueueSyncAck { applied_seq, needs_snapshot }` rather than fire-and-forget
  unidirectional streams. Bi-streams give immediate sequence-gap feedback so an owner can
  re-push a full snapshot without waiting for a separate resync call, while reusing uniform
  16 MiB length-prefixed framing, QUIC stream multiplexing, and `Failure::Transport("peer call failed")`
  error sanitization across every peer operation.

- **Content-addressed blob channel (`wrq/peer-blob/1`, P2):** Job input archives and bounded final
  job log blobs transfer over a dedicated iroh ALPN (`wrq/peer-blob/1`) on the same mgr endpoint,
  separate from the 16 MiB RPC channel (`wrq/peer/1`). Inbound connections verify the peer allowlist
  before reading any header. Job input archives are authorized only for the authenticated executor of
  a live accepted offer matching `(attempt_id, content_hash)`; bounded final job log blobs are
  authorized only for the authenticated owner of that finished attempt matching `(attempt_id,
  content_hash)`. Both sides enforce size caps (defaults: 256 MiB archive, 16 MiB log blob), and the
  receiver verifies the full `sha256:<hex>` digest into a temporary file before persisting or unpacking.

## Version and bounds

- Negotiate exactly the ALPN for the contract major version: draft v1 is `wrq/peer/1`.
  Refuse a connection without a common supported ALPN before decoding requests. Never guess a version from a body.
- Within a published major version, the irpc operation list must preserve existing enum discriminants.
  The pinned emitter sorts operations by **operation ID**, and postcard encodes their positions
  (draft v1 order: `cancel=0`, `claim=1`, `complete=2`, `offer=3`, `policy=4`, `queue_sync=5`, `renew=6`, `status=7`).
  Once published, do not reorder, rename, delete or reuse a slot; never call a new slot without knowing the peer supports it.
  Preserve existing wire field names, types and meanings. New optional fields must work when absent and be ignored
  by old peers; do not send new enum values to a peer that cannot read them. Breaking changes need a new ALPN.
- An irpc message is at most **16 MiB**, including its JSON and envelope. The offer carries only the archive's
  `algorithm:digest` identity, not bytes, paths or download credentials. Use a separate content-addressed archive
  transfer (draft route; the blob spike chooses the transport). Only the authenticated executor of a live accepted
  offer may fetch that offer's hash from the origin. Verify the complete hash before unpacking. Do not start if
  transfer or verification fails; never fall back to embedding bytes in an RPC.

## What a peer learns

Only configured trusted peers may make these calls. Identify the origin and executor by their authenticated
[mgr identities](glossary.md#peer-sites--work-stealing), not by a supplied label, address or key in the body. Check the receiver's
own allowlist, accept policy and capacity limits for every offer; local jobs come first. A policy summary and
pushed peer queue entries are hints, not authorization, a reservation or a promise to accept.

| Call | Request and reply |
| --- | --- |
| QueueSync | Owner-pushed `snapshot`, incremental `delta` (added/updated entries + removed entry IDs), or freshness `heartbeat` carrying monotonic `seq` and filtered stealable entries. Reply with `QueueSyncAck { applied_seq, needs_snapshot }`. No long-poll. |
| Offer | An opaque attempt and lease ID, initial grant, kind, model size if applicable, platform, CPUs, MiB, content hash and policy facts. Reply with the held grant and opaque executing host ID, or a bounded refusal reason. A definitive refusal carries the grant recorded with the decision. |
| Renew | The same attempt and lease plus a newer grant. Reply with the held grant or a refusal. |
| Status | Read one attempt on its lease. Reply with state and the grant used for that report; a finished report also carries its outcome. `unexpected` is distinct from `failed` and `error`. Loss is not an execution outcome. |
| Cancel | Request a stop on one attempt and lease. Reply with its current state, including `cancelling` while stop is unconfirmed; a terminal reply does not change the outcome. |
| Policy | The receiver's coarse kinds, platforms and ceilings for this caller, and whether it takes forge or privileged jobs. No accept lists or details of other peers. |

The offer carries peer-scoped opaque project and job selectors for name-based policy. A future intake maps
selectors to the receiver's configured rules; they are not job names or hashes of guessable names. An absent
or unknown mapping cannot satisfy a name restriction. For forge jobs disclose only the allowed forge,
repository, forge-authenticated actor, branch, event and ref. These are assertions from the authenticated
origin; labels are not proof. Refuse an offer that cannot supply the required facts.

For `queue_sync` entries, disclose only the opaque per-peer `entry_id`, display metadata (`project` as canonical
forge URL + full project path, e.g. `https://github.com/martynovs/wrq`, falling back to bare project name when no
remote exists; `job_name`; optional `branch`), `kind`, `platform`, `cpus`, `memory_mib`, `timeout_secs`, and
coarse `wait_secs`.

Never disclose local worktree paths, owner labels, private keys, tokens, raw logs, hostnames,
host breakdowns, accept lists, or details of other peers through this contract. Keep refusal and outcome fields to defined values; never copy local diagnostics into them.

The only permitted generated `Reply::Failed` is `Failure::Transport("peer call failed")` with that exact text.
Sanitize before serialization; never forward `Api` errors through the generated failure conversion unchanged.
If the boundary cannot ensure the fixed failure, abort the call without a diagnostic payload. Keep the underlying
error, including any response body, local. A failed call does not settle an offer or prove non-start.

Only offer an archive the origin is authorized to share and can send without disclosing forbidden metadata
or credentials. A trusted executor can read transferred bytes; this protocol does not make those bytes private.

## Offer states and lease

The origin owns the job; the executor owns the attempt's admission and stop. Both bind records to the authenticated
counterparty, opaque attempt ID and lease ID. A retry uses new IDs. The origin must not offer the same attempt to
multiple mgrs. Refuse conflicting immutable offer facts under the same IDs. Retain the decision and expiry
fencing across restart so delayed messages cannot reopen terminal attempts.

```mermaid
stateDiagram-v2
    [*] --> offered
    offered --> refused: policy, capacity or invalid offer
    offered --> accepted: executor records acceptance
    accepted --> leased: executor installs live grant
    leased --> running: archive verified and admitted
    leased --> leased: renew or refreshed full offer
    running --> running: renew or refreshed full offer
    accepted --> lost: grant expires
    leased --> lost: grant expires
    running --> lost: grant expires and executor stops
    offered --> lost: origin takes back after grace
    accepted --> cancelling: cancel
    leased --> cancelling: cancel
    running --> cancelling: cancel
    cancelling --> lost: expiry wins
    cancelling --> finished: confirmed stopped before expiry
    leased --> finished: terminal non-start
    running --> finished: execution ends
```

- **Offered:** Journal every grant before sending it, including the first. A grant is an increasing sequence
  and an absolute `expires_at` timestamp in UTC text at millisecond precision, at most **60 s** ahead and bounded by the job timeout.
  Renew every **15 s** while pending; before acceptance is confirmed, resend the full offer with refreshed
  grant and unchanged attempt facts. A missing reply is not refusal or proof of non-start.
- **Accepted / refused:** The executor records the decision and binds acceptance to one host. Acceptance
  is not evidence of start. A definitive refusal records that the attempt was never accepted and returns
  `decision_grant`: the grant held for that decision, even if a later full offer carries a newer one.
  Other refusals, such as conflicts or renewals of expired leases, carry no `decision_grant` and do not settle
  the offer. Read current execution state through Status.
- **Leased / running:** The executor persists and enforces the deadline before allowing any start.
  A renew-only call can update a live lease, not create one. On a repeated full Offer for an already accepted
  attempt with identical immutable facts, apply the same renewal checks: a valid higher sequence and later
  deadline replace the held grant durably while the lease is live. Return acceptance with the same host and
  the grant actually held. An identical held grant returns the same acceptance without changing the deadline.

  Refuse older, conflicting or expired grants without changing the held grant. An expired lease returns
  `stale_lease`; a cancelling or finished attempt returns `terminal`. Neither can be reopened by a full Offer
  or Renew. Never calculate the deadline from message arrival time.
- **Finished / lost:** An executor that misses renewal fences further start, stops execution and keeps the
  reservation until cleanup is confirmed. The clock error bound is **5 s** and expiry detection plus completed
  stop takes at most **5 s**, even across restart or service loss; a host unable to enforce these bounds is
  ineligible.

  For acceptance, a finished report, or a definitive refusal, verify the reported grant was
  issued for the current attempt and accept the reply only before that grant's deadline minus **5 s**.
  For a definitive refusal, use `decision_grant`, not the grant on the latest request. A lost report is
  informational and never shortens grace.

  Late reports cannot settle a replacement. Unless it has definitive terminal evidence,
  the origin may take back only **90 s after the last issued deadline**, even if that grant was never
  acknowledged.
- **Stolen-job sync, failure cap, and reconnect reconciliation (P5 amendment):**
  - Bounded final job logs travel back over `wrq/peer-blob/1` to the authenticated owner of that finished attempt and are stored on the owner site as if the job ran locally.
  - A timed-out `offered` or `stolen` attempt returns to `queued` without requiring `rerun_on_loss = true` and increments that peer's per-job failure counter (`max_steal_failures_per_peer`, default `1`, excluding that peer from re-stealing that job while keeping healthy peers and own local/elastic hosts eligible).
  - On reconnect, the holder of finished pre-expiry results pushes `complete`. The owner atomically accepts and settles the job iff it is still `queued` (or still `stolen` by that exact attempt) and replies `rejected` once started on an own host, offered/stolen by another peer, or already settled, while preserving `deadline - 5 s` fencing for acceptance and definitive refusal (`decision_grant`).
- **Cancel:** Stop renewing and request cancellation of the exact lease. Repeat requests are idempotent.
  Do not treat an unconfirmed stop, timeout or unknown attempt as evidence that no job is running. The same
  expiry and grace apply if the peer cannot confirm a terminal outcome.

**Lost acceptance example:** At 0 s the origin sends a full Offer with grant 1 (deadline 60 s).
The executor accepts on one host, but the reply is lost. At 15 s the origin sends the same immutable
Offer with grant 2 (deadline 75 s). If grant 1 is still live and the attempt hasn't begun stopping,
the executor persists grant 2 and returns acceptance with deadline 75 s. Receiving it before 70 s,
the origin can confirm the same attempt. If the resend arrives after the old lease expires, or after the
attempt becomes terminal, the executor refuses without reopening it. Loss handling still uses the last
issued deadline (75 s).

These are the timing requirements in and the
[placement lease model](https://github.com/martynovs/wrq/blob/main/models/placement-lease/README.md), not measurements of the current runner.
The later accounting protocol and restricted guest intake are separate designs; this draft implements neither.
