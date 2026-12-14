## 1. Parser, admission and CPU pinning

- [x] A sidecar with no `cpus` and no `memory` parses; `cpus = 0` on a sidecar is refused; the job's own fields stay required.
- [x] The job's reservation, admission and memory cap use the job's quota (`ContainerJob::total` is gone); `capped_to` lowers the quota's memory only.
- [x] The override pins every service to the job's CPU ids and limits it to the quota or its sidecar cap; a started service needs no declaration.
- [x] `GLOSSARY.md` and `DESIGN.md` say a job has one quota.

## 2. The memory quota

- [x] The runner watches the sum of the containers' memory and ends the job out of memory when it passes the quota, naming the largest container.
- [x] The client's explanation of an `oom` job says the quota reason.

## 3. Docs and meters

- [x] `docs/pve-operator.md` (new section), `docs/privileged-jobs.md` and `docs/acceptance.md` say a job has one quota; no repo job file declares a per-sidecar value.
- [x] The job page shows one CPU and memory meter for the whole job, a line naming the sidecars that share it, and `oom_reason` (`GET /api/jobs/<id>`).
