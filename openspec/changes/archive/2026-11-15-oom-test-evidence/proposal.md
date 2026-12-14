## Why

Issue #75 reports intermittent `Failed(137)` in `docker_oom_and_start_error` when
Docker drops its OOM flag and the test host cannot expose the container's cgroup.
The runner already follows the best-effort evidence contract from #47.

## What Changes

Probe kernel evidence access with a live labelled container. Keep the memory-kill
assertion strict when that source is readable, Docker reports OOMKilled, or positive
evidence was retained; otherwise permit `Oom` or `Failed(137)` and print the missing source. Include source,
retained evidence and Docker state in diagnostics. Keep production rules unchanged.

## Capabilities

- `acceptance`: make the runner memory-kill check account for unavailable evidence.
