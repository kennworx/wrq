## Why

Issue #47 reproduces memory kills with Docker's OOMKilled flag permanently false on Linux.
Docker-only settlement reports failed(137), losing the resubmission advice.

## What Changes

Retain positive per-container cgroup v2 oom_kill observations before the runtime deletes the
cgroup. Combine this best-effort Linux evidence with Docker's flag. Keep plain exit 137 failed,
saved stop reasons authoritative, and all exit codes unchanged.

## Capabilities

### Modified Capabilities
- `container-runner`: independently retained kernel OOM evidence.

## Impact

The runner gains an in-process observer and per-attempt evidence files. Startup creates containers
before starting them so observation can be registered first. No new privilege, mount or runtime
requirement; unavailable cgroups and non-Linux hosts retain Docker-only behavior.
