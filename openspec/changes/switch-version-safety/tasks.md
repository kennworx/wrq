## 1. Safety and rollback

- [x] `wrq version --check` and the manifest check before a switch; a failing version is refused and nothing is applied.
- [x] A ledger of a newer schema is refused when opened.
- [x] Readiness: a switched-to version that is not ready in time, ends in error or does not start is given up and the version before it is exec'd back.
- [x] A given-up version is not switched to again.
- [x] Retention of the newest three, the running one and the newest eligible launcher-compatible version; skip pruning when the launcher protocol is unknown.
- [x] Tests: the check, the guard, the store, the verb and hangup, the binary end to end (refused, rolled back, pruned) and a Docker test that a running job survives a refused and a rolled-back version.
- [x] The operator guide and the glossary.
