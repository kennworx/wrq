# API Contracts

> Explore the [interactive Scalar API viewer](../api/) directly in the browser (includes a switcher for **Client**, **Runner**, and **Peer** APIs).

All wire contracts in `wrq` are authored in [TypeSpec](https://typespec.io/) under [`contracts/`](https://github.com/martynovs/wrq/tree/main/contracts) and compiled via `just api` into Rust Axum routes, Rust clients, `irpc` protocols, and the TypeScript Web UI client.

| Contract | Source | Transport | Description |
|---|---|---|---|
| **Client API** | [`contracts/client/main.tsp`](https://github.com/martynovs/wrq/blob/main/contracts/client/main.tsp) | HTTP `/api/v1` | Job submission, waiting, windowed logs, status/ls, cancel, TLA+/Quint resume, hosts, stats, and updates |
| **Runner API** | [`contracts/runner/main.tsp`](https://github.com/martynovs/wrq/blob/main/contracts/runner/main.tsp) | QUIC (`noq` / `iroh` `wrq/runner/1`) & Unix socket | Manager ↔ runner attempt preparation, launch, observation, reclaim, cancel, and `runner-info` |
| **Peer API** | [`contracts/peer/main.tsp`](https://github.com/martynovs/wrq/blob/main/contracts/peer/main.tsp) | `iroh` (`wrq/peer/1`) | Manager ↔ manager `policy`, `queue_sync`, `claim`, `offer`, `renew`, `status`, `cancel`, and `complete` |

In CI, `@typespec/openapi3` emits OpenAPI 3 YAML specs for all three contracts and serves them together in the embedded [Scalar API viewer](../api/).
