## 1. CPU reservations

- [x] Reproduce continuous skip-ahead after the wait threshold and cover the escape paths.
- [x] Select and enforce a pool-local CPU reservation and report both sides of it in waiting reasons.
- [x] Document default-only rollout and preserve fallback ledger decoding.
- [x] Protect the oldest waiter against a stream of higher-priority arrivals (#1713).
