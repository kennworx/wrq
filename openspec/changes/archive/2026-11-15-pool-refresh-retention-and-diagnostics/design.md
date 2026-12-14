# Design

## Context

Pool refresh currently uses the same observation path as active attempts, and runner pruning sees historical attempt facts but not the coordinator's current checkpoint references. Host APIs expose one global waiting list on every host.

## Goals / Non-Goals

**Goals:** Keep final coordinator state authoritative during snapshot refresh, make runner pruning follow current durable references, and compute wait explanations from the same host eligibility and ledger rules as placement.

**Non-Goals:** Change single-host service behavior, alter host-loss handling, or change placement order.

## Decisions

- Give finalized snapshot refresh its own task identity and cache-only reconciliation path. This prevents a stale paused runner result from settling a coordinator-cancelled job. Paused jobs use the same path so runner log expiration reaches the HTTP cache without changing their final facts.
- Send a durable set of active attempt identities and current checkpoint attempt IDs with a runner retention operation. The runner uses the set when pruning expired attempt inputs and checkpoint directories; the active attempt identity protects publication that precedes observation. A successful resume or cancellation clears the coordinator reference and the next update allows pruning. Keeping all historical checkpoint facts was rejected because it prevents age and disk-floor cleanup.
- Add a pure host-specific pool diagnostic that applies pin, kind, platform, availability, and ledger admission checks. This reuses placement policy and keeps HTTP presentation from inventing reasons.

## Risks / Trade-offs

- **A runner can keep a retired checkpoint until its next coordinator update** → Updates are sent during periodic pool refresh, and are durable on the runner.
- **A temporarily unreachable runner cannot receive a new reference set** → The last durable set errs toward preserving data; later refresh reconciles it.

## Migration Plan

No state migration is required. A runner without a reference file keeps legacy checkpoint retention until the coordinator writes the current set on its first pool refresh. That first durable set also protects active attempt identities awaiting observation.
