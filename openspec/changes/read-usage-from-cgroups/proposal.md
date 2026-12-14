## Why

Issue #444 (step 2 of #433): the sampled CPU and memory only feed the job page (graph, live numbers,
peak memory) and the memory-quota watch, yet each sample started `docker stats` child processes, and
the runner sat at 16 to 22 percent CPU almost idle.

## What Changes

- The usage of the running containers is read from their cgroup v2 files (`memory.current`,
  `memory.stat`, `cpu.stat`) by a `Sampler`, with no child process. The numbers keep their meaning:
  CPU in thousandths of one CPU (from the growth of `usage_usec` between two samples), memory in
  bytes (current less inactive file cache, as `docker stats` counts it).
- The runner unit mounts the host's cgroup tree read-only at `/host-cgroup` and sets
  `WRQ_CGROUP_ROOT`; `docs/pve-operator.md` says so.
- The fake Docker writes the cgroup files of a container (`set_memory_use`, `set_cpu_usec`) under a
  tree that `FakeDocker::on_path` names in `WRQ_CGROUP_ROOT`. Its `hang_stats` and the test that used
  it are removed: nothing calls `docker stats` any more.

## Capabilities

### Modified Capabilities
- `container-runner`: usage is read from cgroup files, not from `docker stats`.

## Impact

`wrq-runner` (`stats.rs`, `oom.rs`, `runner.rs`, `lifecycle.rs`), the fake Docker (`fixture.rs`), the
unit written by `just runner-up`, `docs/pve-operator.md`, the GLOSSARY entry **Poll round**.

## Non-goals

`memory.peak` (it counts page cache, which the numbers do not); the Docker stats API fallback, taken
only if rootless Podman refuses the mount.
