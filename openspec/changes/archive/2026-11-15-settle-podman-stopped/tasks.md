## Implementation
- [x] Reproduce stopped settlement failure with recorded inspect state data
- [x] Recognize only non-running stopped containers with a completed timestamp after start
- [x] Cover unfinished, created, running, exit-code, OOM and timeout cases
- [x] Self-review, run project checks and archive the completed change

Validation on macOS with local Docker Desktop: six lifecycle tests, workspace clippy,
and all 237 gate tests passed, together with CRAP, per-function coverage and docs.
One self-review round found no major issue. Verification on the CI host remains with #44 after merge.
