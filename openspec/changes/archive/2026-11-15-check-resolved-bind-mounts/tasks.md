## Implementation

- [x] Reproduce the unresolved-source refusal with regression tests (two expected failures).
- [x] Defer unresolved sources and validate the resolved config before resource creation.
- [x] Cover the repository CI Compose config and failed resolution (four focused tests pass).
- [x] Update specifications and validate all specifications in strict mode.
- [x] Self-review round 1: no major issue; clippy: zero warnings.
- [x] Provide Project checks through `just ci clippy` and `just ci gate` with Docker's `default` context.
- [x] Add a separate repository-gate execution proof, excluded from regular gates to avoid recursion.
- [x] Archive the validated change and run final formatting before committing.
