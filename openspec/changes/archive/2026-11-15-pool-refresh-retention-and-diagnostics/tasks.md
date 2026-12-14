# Tasks

## 1. Finalized snapshot refresh

- [x] 1.1 Separate paused and ended snapshot refresh from active attempt settling; verify cancellation remains Ended after refresh and SQLite restart.
- [x] 1.2 Refresh paused snapshot targets; verify runner expiration removes the cached HTTP log while the API preserves paused state and outcome.

## 2. Checkpoint retirement

- [x] 2.1 Publish durable active-attempt and current-checkpoint references to each runner; verify runner protocol accepts update and retirement requests.
- [x] 2.2 Prune expired checkpoint inputs only when unreferenced; verify active publication is protected and pause-resume-success and pause-cancel retire old files.

## 3. Host wait diagnostics

- [x] 3.1 Add host-specific eligibility and admission reasons; verify pin, kind, platform, availability, CPU/memory capacity, earlier queue and eligible cases.
- [x] 3.2 Render per-host waiting reasons in the API; verify pinned TLA waits show memory on the owning host and the pin on an incompatible host.

## 4. Documentation and integration

- [x] 4.1 Link the coordinator README to pool operations and document reference retirement and paused log expiry; verify links and OpenSpec strict validation.
- [x] 4.2 Run focused regressions, Clippy, the full gate and formatting on the published head; verify all pass.
