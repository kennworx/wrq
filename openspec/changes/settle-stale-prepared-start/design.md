## Decisions

- Ordinary readiness carries no token. The pool binds readiness to the selected runner instance. At start, the combined service and the runner handling a runner-bound pooled start issue a token for the inspected local IDs, including the versioned declared base image. They recheck the exact claim under the claim lock before saving the attempt. Base image pruning keeps its separate retention policy.
- If inspection finds a missing image before issuing a token, the stale start has no claim to release. On a local start error with a token, release only the exact claim still in Ready. Starting still requires create settlement; a release error is logged without replacing the original start outcome.
- Use the same retry limit as the pool. Restore the original queue entry and release admission together when retrying; a pending cancellation wins even at the limit.
