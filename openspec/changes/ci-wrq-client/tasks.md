## Implementation

- [x] Test first: a fake `cargo` in `just/tests/ci-via-test.sh` for the build once, the reuse, the target directory, a failed build, no `cargo` and the script mode.
- [x] Build the client into `tmp/wrq` in `just/scripts/ci-via.sh` when none is found.
- [x] Document the client build and that the wrq path takes no CI slots in `just/README.md`.
- [x] Validate the OpenSpec change and run the project checks.
- [x] Check on the job host: a cancelled `just ci gate` leaves no container; two gates at once are both admitted and run together (2026-11-17, Docker-backed tests failed on timing in both runs, see the Merge Request).
