## 1. Metric store (MR 1)

- [x] Implement the `SampleStore` interface and a separate SQLite file with batched writes and range queries.
- [x] Test batching, container identity, nullable final CPU and reopening the store.

## 2. Runner sampling (MR 2)

- [x] Wire the runner's one-second readings to five-second per-container samples and carry their attributes and optional `memory.peak` to the store; test unavailable peaks.
- [x] Preserve the last successful cumulative CPU reading through settlement, with missing readings unknown.
- [x] Deliver samples only with the coordinator's observation of their attempt, so the runner's own polls and maintenance lose none; cap what one attempt keeps waiting.
- [x] Test a short attempt's final reading, the cap, delivery to the store and that samples stay out of the saved state.
