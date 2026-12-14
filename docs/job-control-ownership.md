# Job control ownership and its limit

The owner narrowed on 2026-11-23: reads remain open, but job controls must respect the
submitting worktree. This is a **cooperation filter, not an authentication barrier**. The CLI
sends its worktree; the coordinator checks the claimed path against the job's source and, for a
shared model job, its references. This claimed path is not authenticated. When the coordinator
has `manager_credential_file` configured, omitting the worktree no longer bypasses the check for
cancel, pause, or resume (including page controls that omit it). Without that setting, unscoped
requests retain their legacy behavior.

`cancel`, `priority`, `tla pause`, `tla resume` and a `wait` with a foreground lease use the
check. Acquiring a foreground lease on an existing live job also checks the submission's source
before recording the lease or a new reference. `wait` without a lease, logs, `ls --all`, `status` and `queue
status` are open reads. The HTTP API and page can show other worktrees' jobs: for example,
`GET /api/jobs` is not authenticated. Queue hold, queue release and reload are reserved by the
operator rule for the owner or Manager, but the runner does **not** enforce that class. Other
model-job controls (`freeze`, `unfreeze`, `hold`, `release`) likewise do not use the worktree
check. The implemented boundaries are in [`check_control_ownership`](../crates/wrq-coordinator/src/coordinator.rs)
and [`check_queue_control_ownership`](../crates/wrq-coordinator/src/http_adapter.rs). Agents must
follow the job-ownership rule in `AGENTS.md` regardless of what a request permits.

With a client URL, `wait` follows output over HTTP and `run` renews its foreground lease through
`POST /api/v1/client/lease`. The lease route uses the same coordinator ownership check as exec.
Without a URL, or when the first connection cannot open, the client uses exec. This describes
current behaviour, not a promise that a client-supplied path proves identity.

## Manager job controls

The **Manager credential** authorizes cancel, `tla pause` and `tla resume` across worktrees,
without changing which job kinds or phases accept those controls. Use
`--manager-credential PATH` on the control command or set `WRQ_MANAGER_CREDENTIAL_FILE` to the
path of a private 0600 file outside every repository. `cancel --all` requires the credential
and selects jobs eligible for cancellation in the current worktree, or in the exact named
`--project`. For Forgejo CI, use the project shown by `wrq ls`: the resolved `owner/name` or,
while unresolved, `repo-<id>`. If a bulk cancellation reply is lost, the CLI reports an unknown
outcome rather than retrying against a scope that may contain new jobs. The
coordinator compares the presented value against its own file in constant time; a refused
override does not distinguish absent, unreadable and wrong credentials. Each applied action is recorded
in the job note and coordinator log. The CLI sends the value only over HTTPS or through exec's
stdin; it does not mount the file into jobs or pass it in their environment. A job with the
container daemon socket or an external host mount can read host files, the Manager credential
included; do not give such access to untrusted jobs.

## Control refusal inventory

For the job and queue write verbs, this is a principal refusal of each verb, not an exhaustive
list of malformed requests or host faults. The coordinator sends the same
error text and code on HTTP and exec for the HTTP client routes; `wrq` prefixes its stderr with
`wrq:`. A usage or control refusal is code 64. An I/O, storage or runner fault is code 70; a
connection failure after retries is code 69. HTTP status and process exit code are distinct.

| Verb | Refusal text and code | Test coverage |
| --- | --- | --- |
| `cancel` | Other worktree: `job <id> belongs to worktree <worktree>` (64); unknown id: `unknown job id` (64); CLI `cancel --all`: `cancel --all requires a Manager credential` (64). | `http_tests::other_worktree_job_controls_are_refused_by_http_and_exec`, `http_tests::generated_cancel_matches_exec_for_id_scope_and_refusal`, `wrq-cli/tests/cli.rs::job_controls_send_the_callers_worktree_and_report_refusals`. |
| `priority` | Other worktree: same ownership text (64); a job not queued: `only a queued job can change priority` (64). | `http_tests::other_worktree_job_controls_are_refused_by_http_and_exec`; `wrq-core/src/ledger_tests.rs::priority_changes_preserve_equal_priority_fifo_and_refuse_nonwaiting_jobs` covers the state rule. |
| `pause` | Other worktree: same ownership text (64); wrong phase: `only a running job can pause` (64); container: `pause is refused: a container job accepts only cancel and priority` (64). | `http_tests::other_worktree_job_controls_are_refused_by_http_and_exec`, `controls_tests::pause_marks_a_running_job_and_a_finished_attempt_clears_it`, `controls_tests::a_container_job_refuses_pause_freeze_and_hold`. |
| `resume` | Other worktree: same ownership text (64); wrong phase: `only a paused or OOM TLA job can resume` (64); no checkpoint: `job has no kept checkpoint; submit it again with a larger size` (64). | `http_tests::other_worktree_job_controls_are_refused_by_http_and_exec`, `resume_tests::resume_refuses_unknown_container_live_and_missing_checkpoints`. |
| `wait` with lease / acquisition on existing live job | Other worktree: same ownership text (64); a nonmatching lease: `foreground lease does not match` (64); an already-owned model job: `job already has a foreground owner; use wait` (64). | `coordinator_tests::lease_wait_checks_worktree_but_plain_wait_is_open`, `service_tests::socket_wait_scopes_lease_renewal_but_not_reads`, `submit_tests::another_worktree_cannot_acquire_a_live_models_foreground_lease`, `submit_tests::optional_foreground_model_checking_owns_a_coalesced_job`. |
| `submit` / `run` | Default TLA policy: `TLA jobs must use submit and wait` (64); acquiring a lease on another worktree's existing live model uses the ownership refusal above (64). | `submit_tests::tla_policy_validation_and_capabilities_are_enforced_on_the_host`, `submit_tests::another_worktree_cannot_acquire_a_live_models_foreground_lease`. |
| `tla freeze` | Wrong phase: `only a running job can freeze` (64); a container gets `freeze is refused: a container job accepts only cancel and priority` (64). No worktree check is enforced. | `controls_tests::freezing_a_model_job_frees_its_cpus_and_unfreezing_waits_for_them`, `controls_tests::a_container_job_refuses_pause_freeze_and_hold`. |
| `tla unfreeze` | Wrong phase: `only a running job can unfreeze` (64); a container gets `unfreeze is refused: a container job accepts only cancel and priority` (64). No worktree check is enforced. | `controls_tests::a_container_job_refuses_pause_freeze_and_hold`, `controls_tests::freezing_a_model_job_frees_its_cpus_and_unfreezing_waits_for_them`. |
| `tla hold` | Wrong phase: `only a queued job can hold` (64); a container gets `hold is refused: a container job accepts only cancel and priority` (64). No worktree check is enforced. | `controls_tests::a_held_model_job_stays_queued_and_status_says_why`, `controls_tests::a_container_job_refuses_pause_freeze_and_hold`. |
| `tla release` | Wrong phase: `only a queued job can release` (64); a container gets `release is refused: a container job accepts only cancel and priority` (64). No worktree check is enforced. | `controls_tests::a_held_model_job_stays_queued_and_status_says_why`, `controls_tests::a_container_job_refuses_pause_freeze_and_hold`. |
| `queue hold` | No ownership refusal is enforced. Holding an already-held queue succeeds and keeps its original hold. | `http_tests::generated_queue_controls_match_exec`. |
| `queue release` | No ownership refusal is enforced. Releasing a free queue succeeds. | `http_tests::generated_queue_controls_match_exec`. |
| `reload` | No ownership refusal is enforced. A bad host config says `the host config <path> is refused and the running config stays: <error>` (64); storage and runner faults use 70. | `http_tests::generated_queue_controls_match_exec`, `reload_tests::a_file_that_is_not_toml_is_refused_with_its_line_and_the_old_config_stays`. |

Test module names above are under `crates/wrq-coordinator/src/` unless another path is given.
The parity tests exercise refusals as well as success; some state-rule tests check that an error
occurs without asserting every word. They are not proof of authentication.
