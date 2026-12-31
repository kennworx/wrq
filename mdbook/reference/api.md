# API Contracts

> Explore the [interactive Scalar API viewer](../api/) directly in the browser (includes a switcher for **Client**, **Runner**, and **Peer** APIs).

The [TypeSpec](https://typespec.io/) files in [`contracts/`](https://github.com/martynovs/wrq/tree/main/contracts) define the three APIs.

| Contract | Source | Transport | Description |
|---|---|---|---|
| **Client API** | [`contracts/client/main.tsp`](https://github.com/martynovs/wrq/blob/main/contracts/client/main.tsp) | HTTP `/api/v1` | Job submission, waiting, windowed logs, status/ls, cancel, TLA+/Quint resume, hosts, stats, and updates |
| **Runner API** | [`contracts/runner/main.tsp`](https://github.com/martynovs/wrq/blob/main/contracts/runner/main.tsp) | QUIC (`noq` / `iroh` `wrq/runner/1`) & Unix socket | Manager ↔ runner attempt preparation, launch, observation, reclaim, cancel, and `runner-info` |
| **Peer API** | [`contracts/peer/main.tsp`](https://github.com/martynovs/wrq/blob/main/contracts/peer/main.tsp) | `iroh` (`wrq/peer/1`) | Manager ↔ manager `policy`, `queue_sync`, `claim`, `offer`, `renew`, `status`, `cancel`, and `complete` |

#### `api.utc-time`

Time fields marked `date-time` round-trip as UTC text with exactly three fractional digits and a `Z` suffix, for example `2026-01-01T00:00:00.000Z`.

#### `api.duration`

Duration strings carry an explicit unit, such as `1500ms`. Unitless, negative and out-of-range values are invalid.

These wire encodings do not change the database’s [numeric timestamp columns](../operating/state-and-restarts.md).

In CI, `@typespec/openapi3` emits OpenAPI 3 YAML specs for all three contracts and serves them together in the embedded [Scalar API viewer](../api/).

The generated Rust code, including the `irpc` protocols, lives in
`crates/wrq-api/src/generated/`. The React Query hooks in `ui/src/api/queries.ts`
use `ui/src/api/generated/apiClient.ts`. Generated code is excluded from CRAP
and coverage checks for hand-written code.

#### `client.api-contracts`

Regenerating the client, runner and peer contracts with `just api` must reproduce the checked-in Rust and TypeScript output without a diff.
