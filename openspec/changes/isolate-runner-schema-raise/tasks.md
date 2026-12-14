## 1. Isolated SQLite module

- [x] Preflight required and available space, and copy both ledgers with counted progress.
- [x] Retain a live original observation and publish only after the final check under lock.
- [x] Test refusal and cleanup on both sides of the rename, including committed WAL.

## 2. Launcher integration

- [x] Integrate cooperative eligibility, authenticated publication readiness and watchdog progress in the launcher.
- [x] Keep the internal policy switch off.

## 3. Activation (#1280)

- [x] Defer public requests and reopen the published ledger before enabling the switch.
