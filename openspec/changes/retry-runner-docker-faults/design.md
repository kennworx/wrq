## Decisions

Handle not-found at the object operation so the rest of the pass can continue. Retry failed reconciliation or maintenance passes, not job starts or arbitrary Docker mutations. The combined service keeps answering requests during back-off, and periodic retries release maintenance exclusion between passes. A failed absence check does not release a job's reservation. Non-Docker failures retain their existing handling.
