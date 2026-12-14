## 1. Reproduce
- [x] Add the deterministic fake layout restart and show the regression failing.

## 2. Preserve and pause
- [x] Link and verify committed checkpoint snapshots before replacing the previous one.
- [x] Bound cap grace and report checkpoint selection and age or explicit absence.
- [x] Keep durable settlement and resume paths idempotent.
- [x] Enable and run the real Quint resume regression after #60 merges.

## 3. Verify and document
- [x] Exercise snapshot and supervisor failure paths and real TLA resume.
- [x] Document the polling window and validate OpenSpec strictly.
- [x] Run clippy, gate, format and self-review before requesting review.
