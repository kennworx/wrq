## Implementation

- [x] Reproduce with a fake Docker whose follower never returns (`just/tests/ci-stall-test.sh`).
- [x] Poll the container beside the follower and add `WRQ_CI_TIMEOUT`.
- [x] Report exit 124 with the timeout line as `FAILED (timeout)`.
- [x] Bound the final `docker wait` by the cap too.
- [x] Document the setting in `just/README.md`.
- [x] Validate the OpenSpec change and run project checks.
