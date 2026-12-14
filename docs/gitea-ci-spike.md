# Gitea CI spike

**Launch prerequisite for:** Do not launch the ephemeral runner unless Gitea binds the claim to the admitted job or enforces a routing constraint that prevents a different job from being assigned before execution. Exact runner labels alone do not provide that guarantee. In step 7 the runner configured for job 7 (`[wrq-ci, cpu-1, mem-2]`) took older job 6 (`[wrq-ci]`). If Gitea inherits wrq's current CI sizing defaults, this can run a 4 CPU/8 GiB job under a 1 CPU/2 GiB admission. The launch acceptance case must queue the older subset and verify it never starts under the smaller admission.

Verify the actual `job_id` from `task started` before settling the admitted job. This avoids misattribution but cannot prevent the wrong execution. If the intended job disappears and the runner has not claimed work, withdraw the idle registration and reconcile instead of taking its exit as a workflow failure.

## Setup and discovery (steps 1–5)

1. On `agents`, started `gitea/gitea:28.4.0` on a dedicated local Docker Engine 26.1.5 bridge (`wrq-1519-net`) with SQLite, `INSTALL_LOCK`, and a loopback-only published HTTP port. `/api/v1/version` returned `28.4.0`. The other image was `gitea/runner:6.2.0`. No shared forge, remote Docker daemon, or external credentials were used for the experiment.
2. Created an admin and minted its token on the disposable Gitea. No credentials were printed.
3. Added `t.yml` with `runs-on: [wrq-ci, cpu-1, mem-2]` to `.gitea/workflows` in `spike/actions`, and the same file to `.forgejo/workflows` in `spike/forgejo-only`. The first dispatch returned 204; the second returned 404 (`workflow "t.yml" doesn't exist`) and its run list had `total_count: 0`.
4. `POST /admin/actions/runners/registration-token` returned an object with a `token` field.
5. With no runner online, `GET /admin/actions/jobs?status=queued` returned `total_count: 1` and job `id: 1`, `run_id: 1`, `runner_id: 0`, the three labels, `head_sha: 5bf524838322b151be46ff07626b9b61b1fef0ae`, `url` and `run_url`. `GET /repos/spike/actions/actions/runs/1` returned `actor.login: spike` and `event: workflow_dispatch`.

## Runner and socket (steps 6–8)

6. Started `wrq-1519-one` with `GITEA_RUNNER_EPHEMERAL=1` and the three labels (each mapped to `docker://alpine:3.22`). It ran job 1 successfully and exited 0. The spent registration was removed from the runner and the admin runner list was empty after completion.
7. Queued older job 2 `[wrq-ci, cpu-2, mem-2]`, then job 3 `[wrq-ci, cpu-1, mem-2]`. The latter label set on `wrq-1519-two` picked job 3 (`task_id=2`); job 2 stayed queued with `runner_id: 0`. Then queued job 6 `[wrq-ci]` before job 7 `[wrq-ci, cpu-1, mem-2]` and launched the same three-label configuration. It picked job 6 (`task_id=5`); jobs 2 and 7 stayed queued. An exact match does not outrank an older compatible subset.
8. Pointed `container.docker_host` at a Unix socket opened by wrq's existing `Runner::start_ci_socket` against the local daemon, using a scratch harness. **The network join worked:** the runner created its own IPv4 bridge, Docker emitted `network connect` for both the job and the `httpd:alpine` service, both container creates carried `wrq.ci.task-owner`, and the job successfully wrote and read back data on the named volume `wrq-1519-workflow-volume` and fetched `http://web/`. Job 4 finished successfully (`task_id=3`). This verifies network membership for the generated job and service containers, not which HTTP request produced the Docker event or whether the production deployment can reach a forge over that bridge.

## Tasks, gate status and withdrawal (steps 9–12)

9. After jobs 1 and 3 finished, `GET /repos/spike/actions/actions/tasks?page=1&limit=1` returned `total_count: 2`, `workflow_runs: [{id: 2, status: "success", …}]`; page 2 returned `id: 1`, also `success`, with the same total. The `id` on this endpoint is the **task ID**, not the job ID (job 3 produced task 2).
10. Ported the publisher and checkout from [`.forgejo/workflows/gate-main.yml`](https://git.pve.local/sergey/wrq/src/commit/8e898558626e2f3a5a3591e9d2eefd9b6b5042f4/.forgejo/workflows/gate-main.yml) into the private test repository's `.gitea/workflows/gate-main.yml`. Used a locally minted `write:repository` token in the `WRQ_GATE_STATUS_TOKEN` secret. Both `gate/main` POSTs returned 201 (the workflow checks the response code); listing the commit statuses returned `pending` and `success`. `x-access-token` + `github.token` fetched SHA `5627612ead31fcb481c8e533ecb6dac3ff9f2fba` from the private repository, and the detached checkout matched `GITHUB_SHA`. This fixture used manual dispatch, plain HTTP on the private bridge, and a SHA check in place of the full project gate.
11. The exact one-job daemon lines and Docker container names are below. An ephemeral runner with no matching task remained running during an 8-second bounded wait; the wait timed out (124), not the runner. There was no natural exit code in that observation.
12. Confirmed idle runner `wrq-1519-idle` (`id: 5`, `status: online`, `busy: false`, `ephemeral: true`), then sent `DELETE /admin/actions/runners/5`. It returned 204, the admin runner list became empty, and within the 12-second post-delete wait the daemon exited **1** without a `task started` line:

   ```text
   time="2026-12-07T06:11:22Z" level=error msg="server rejected the runner as unregistered, stopping poller" error="unknown: rpc error: code = Unauthenticated desc = unregistered runner"
   time="2026-12-07T06:11:22Z" level=info msg="runner: wrq-1519-idle shutdown initiated, waiting 0s for running jobs to complete before shutting down"
   ```

## One-job evidence

```text
time="2026-12-07T06:07:36Z" level=info msg="Starting runner daemon"
time="2026-12-07T06:07:36Z" level=info msg="runner: wrq-1519-one, with version: v6.2.0, with labels: [wrq-ci cpu-1 mem-2], declare successfully"
time="2026-12-07T06:07:36Z" level=info msg="removed the spent ephemeral registration \".runner\""
time="2026-12-07T06:07:36Z" level=info msg="task started" actions_url="https://github.com" address="http://wrq-1519-gitea:3000" job=target job_id=1 repository=spike/actions run_id=1 run_number=1 task_id=1
time="2026-12-07T06:07:36Z" level=info msg="runner: wrq-1519-one shutdown initiated, waiting 0s for running jobs to complete before shutting down"
```

Names from Docker's container events:

- One-job baseline: `GITEA-ACTIONS-TASK-1-WORKFLOW-Label-probe-JOB-target-target-git-cf45377be4341cc6f10f162b6a2f5dcb6fdb26dbc14fb21b8285b4f0b3d38f32`
- Filtered job: `GITEA-ACTIONS-TASK-3-WORKFLOW-Socket-probe-JOB-socket-socket-gi-261fd97fd76634927217ea4f5d2bee3be660feac48e7e6229cbc6ea5ba0d6242`
- Filtered service: `GITEA-ACTIONS-TASK-3-WORKFLOW-Socket-probe-JOB-socket-socket-gi-75a2ef7ba0165076add49215061535504db9bedbf4ef83ff470fd1a3dac412c9`

The `GITEA-ACTIONS-TASK-<id>` prefix uses the task ID, including for service containers. In the one-job baseline, `job_id` and `task_id` coincided; in the later runs they did not. Use the structured log fields for correlation, not the truncated names or the runner's exit code alone.
