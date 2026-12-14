## 1. Fenced take-back

- [x] Requeue an opted-in fenced loss under a fresh attempt identity and preserve the prior reservation until cleanup.
- [x] Negotiate fenced successors without extending eligibility to other non-initial attempts.
- [x] Cover loss, stale reports, queue order and the loss limit with fake-pool tests and document rollout.
