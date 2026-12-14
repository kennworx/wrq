## 1. Adopt and answer

- [x] A Docker test: a job survives a runner restart, is adopted by label and ends with its own outcome and output.
- [x] The service reconciles on a thread and answers meanwhile; `Response.recovering`, `GET /api/status`, the banner, `wrq status`/`ls` say recovering.
- [x] Every client call retries a connection fault for `WRQ_RECONNECT_SECS` and names the wait in its exit 69.
- [x] Tests: `a_running_job_survives_a_runner_restart_and_ends_truthfully`, `status_says_recovering_while_the_runner_reconciles`, `a_client_retries_during_the_start_before_exit_69`.
- [x] The glossary, `DESIGN.md` and the operator guide.
