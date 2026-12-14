## 1a. Candidate and version history

- [x] Declare a candidate build job and share manifest generation with operator deploy.
- [x] Migrate SQLite, import existing versions once, and record successful and failed builds.

## 1b. Submission and publication (#1173)

- [x] Submit through the trusted local path off the coordinator loop with durable coalescing and the host build quota without a timer.
- [x] Reconcile after restart and publish a staged version atomically without enabling the switch.
- [x] Verify HTTPS fetch in a separate bare repository and pass only the verified source archive to the build job.
- [x] Wire the host-local production read-only Git credential for isolated fetches (#1205).
