## Decisions

- Start a non-overlapping sweep after readiness. Cancel inventory on stop and join the sweep before live exec.
- Inspect labels and container references, then remove by immutable ID without force or parent pruning. Both the sweep and build-cache eviction persist a reservation under the claim lock; only an acknowledged success clears it.
- Give runner-scoped prepared images a one-hour default floor. At create the runner records a claim even for a tokenless start, without changing dispatch. A lost create reply does not release the claim.
- Defer runner version images and launcher retention to #1291.
