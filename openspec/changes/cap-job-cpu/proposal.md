## Why

A pool job's sidecars can collectively exceed the job's CPU declaration when only individual container quotas apply (#1423).

## What Changes

- On configured hosts, create one verified kernel CPU quota before starting any containers of an attempt.
- Use the same parent for Compose services and Forgejo task containers, preserving existing child limits.
- Keep the host cgroup mount read-only and clean up the quota after the workload.

## Impact

- Affected capability: `container-runner`.
- The job host requires an owner-installed user-systemd helper.
