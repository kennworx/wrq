## 1. Internal apply preparation

- [x] Check volume prerequisites and schema confirmation.
- [x] Back up the ledger before handing off to the existing switch at a quiet point.
- [x] Keep public apply and rollback disabled during preparation.

## 2. Public apply and rollback

- [x] Expose the existing switch and durable apply settlement through HTTP and CLI.
- [x] Confirm schema changes explicitly and record operator-requested rollback.
- [x] Document the commands and verification after rollback.
- [x] Exercise public outcomes, Job continuity, busy refusals and reply-before-handoff with fake Docker.
