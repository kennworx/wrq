## 1. Implement and verify

- [x] Route the main gate through wrq at its lowest priority.
- [x] Publish pending and the gate result for the same pushed commit using the repository Actions secret.
- [x] Refuse explicit update switches and defer automatic apply while a Forgejo one-job is active.
- [x] Test status requests and admission and apply behavior without a live Forge.

## 2. Operator rollout

- [ ] Install the supporting runner and repository-scoped secret, then verify the publisher and update reader on a real merged head.
- [ ] Leave production autoupdate off until ten consecutive merged heads have status evidence and the owner enables it.
