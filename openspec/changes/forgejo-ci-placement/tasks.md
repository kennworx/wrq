## 1. Placement

- [x] Add `api_url` to the `forgejo` host-config table.
- [x] Record handles durably with their jobs and forget them after the grace.
- [x] Queue a CI container job for each new handle through the ledger or pool.
- [x] Write the runner config for the pinned CPUs before the container starts.
- [x] Poll at the interval in a thread and report a problem once per change.

## 2. Checks

- [x] Unit tests for placement, deduplication across a restart, the forget grace and problems.
- [x] A Docker-backed test against a fake Forgejo API and a fake one-job image.
