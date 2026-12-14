## 1. Launcher core

- [x] Select a compatible volume version before reading config or state, excluding a version given up by a live switch.
- [x] Supervise the selected executable, forward signals and return its status; keep the image fallback and live-switch handover.
- [x] Test selection, failure to spawn, image fallback, live-switch marker and signal forwarding with a disposable volume.
- [x] Record the launcher term and this step's behavior; leave the remaining #619 steps for their own changes.
- [x] Record early refusals, skip bad versions until a newer candidate, relay diagnostics and try older candidates without treating a stop signal as a refusal.
- [x] Read the ledger schema without write access before each candidate and skip older versions, with WAL, missing-ledger, migration and fallback tests.
- [x] List volume versions through HTTP and exec.
- [x] Retain the newest eligible launcher-compatible candidate along with the running and newest three versions; skip pruning when the launcher protocol is unknown.
- [ ] Support explicit bad-marker retry.
