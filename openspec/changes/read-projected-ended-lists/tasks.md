## HTTP client list

- [x] Merge pending and ready jobs in one read snapshot.
- [x] Add regressions for previous-client decoding, parity across 7,000 jobs and zero payload reads across 100,000 projected jobs.

## Page list

- [x] Merge pending and ready page rows in one read snapshot, retaining filters and cursor behavior.
- [x] Add regressions for older page clients, parity over 7,000 ended jobs, a half-backfilled ledger, and no payload reads over 100,000 ready jobs.

## Stats

- [x] Read ready and pending ended jobs and their waits in one read snapshot.
- [x] Test the previous Stats wire type, parity over 7,000 ended jobs, a half-backfilled ledger, and no SQL payload reads over 100,000 ready jobs.
