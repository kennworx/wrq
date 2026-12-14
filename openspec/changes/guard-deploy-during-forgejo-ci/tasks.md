## 1. Guard the live deploy

- [x] Check the target's local job list and test refusal, force override and unavailable evidence.
- [x] Document the point-in-time check and how to hold the queue before switching.

## 2. Retire unused quarantined placement data

- [x] Exclude `ci-sockets` and its quarantine variants from attempt listing.
- [x] Test maintenance with a retained container and again after it is removed.
