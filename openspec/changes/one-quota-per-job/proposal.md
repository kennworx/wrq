## Why

A container job declares `cpus`, `memory` and a timeout, and every sidecar declared its own `cpus` and `memory` too; the job's resources were the sum. Every compose project with a database or a cache had to split its budget by hand, and the split was wrong most of the time: the history shows jobs declaring 5 to 8 times the memory they use. The owner decided on 2026-11-18 that a job has one quota that all its containers share, and a sidecar declares nothing (#315). Issue #1353 in the external project waits for it.

## What Changes

- The job file accepts a sidecar with no `cpus` and no `memory`. A sidecar's `cpus` and `memory`, when present, are a cap inside the job's quota, never an addition to it. The "is missing" error stays for the job's own fields.
- The job's reservation, its admission and the host's memory cap use the job's own `cpus` and `memory` only.
- The compose override pins every service to all the CPU ids the ledger assigned, so the services share the job's CPUs by construction. A service's `cpus` and `mem_limit` are the job's, or its sidecar cap when that is lower. A started service needs no declaration.
- Each container is limited to the quota by the kernel, and the runner adds up their memory on its tick: when the sum passes the quota the job ends out of memory with the reason "the job passed its memory quota of N GiB (largest: `db`, M GiB)". The watch is the runner's sample, not a cgroup of the project, so it needs no privilege on the host and works on Docker Desktop too (#315, the design comment).

## Capabilities

### Modified Capabilities

- `job-file`: a sidecar declares nothing or a cap; a job's resources are its quota.
- `coordinator-api`: the job detail carries `oom_reason`; the page shows it with one meter for the job.
- `container-runner`: the sum of the containers' memory is held to the quota.
- `compose-override`: every service pinned to all the job's CPUs; no declaration needed for a started service.

## Impact

`wrq-core` (`ContainerJob`, `SidecarCap`, `compose_override`), `wrq-runner` (the sum watch, `Attempt.oom_reason`), `wrq-coordinator` (reservation from the quota; the attempt status carries the reason), `wrq-cli` (the explanation), `wrq-fake-docker` (`set_memory_use`), `examples/compose-db`, `GLOSSARY.md` (**Job quota**, **Sidecar**), `DESIGN.md`. An old job file with per-sidecar values still runs: they become caps. The new `oom_reason` field defaults to absent, so old state and old peers read and write as before.
