# Recordless `runner-cancel` Teardown Model

Bounded Quint model of `wrq_core::decide_recordless_cancel`, `wrq_core::recordless_safe_to_release`, `runner_service.rs`, and `wrq_runner::Runner::cleanup_recordless` when an attempt record (`attempts.sqlite` / `state.json`) is missing or corrupt while owned containers and non-persistent volumes still exist on the runner.

## What it checks

- **No premature release:** the manager never transitions to `Ended` or releases the ledger while owned containers or non-persistent volumes remain.
- **Persistent and foreign isolation:** `wrq.persistent=true` volumes and foreign containers are never touched.
- **Read-only poll:** `runner-poll` never destroys resources.
- **Fail-closed on corruption:** unreadable/corrupt records never trigger recordless teardown or release the ledger.
- **Lock serialization:** recordless teardown never races with an in-flight start.
- **Progress under retry:** after a transient teardown failure (`CancelRecordlessRetry`), a subsequent `runner-cancel` cleans up remaining resources and settles cleanly.
