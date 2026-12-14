## Context

`Ended` is durable before Docker cleanup, so it is not itself evidence that a grant can be returned. A successful Docker cleanup is evidence. Waiting for an empty transient slice after that point adds no container safety and need not repeat inventory.

## Decisions

- Keep `cleaned` as the settlement proof. Persist it after ordinary Docker cleanup; the coordinator already releases the grant on that observation. Keep the existing quota marker until the host acknowledges slice removal and protect it from attempt pruning. Requeue it on restart. Placement-lease cleanup still requires the helper acknowledgement inline.
- Run quota retirement on its own thread, with the existing per-attempt backoff. Report Docker pass duration and quota pass duration separately.
- Only the owned slice is inspected. The helper pins each process identity with a pidfd, verifies its executable and membership, and asks the same local Podman store about the full container ID. It signals only after an explicit not-found result. Unknown processes, existent containers and lookup errors are not signaled. Stop the slice only after its cgroup is empty.
- Use `retire` so an old helper refuses before acting. Do not fall back to `remove`, which on an old helper can kill the entire slice. The updated helper handles both verbs with the same checked retirement for older runners. Keep the response prefix; a refusal may append one bounded line with process details.
