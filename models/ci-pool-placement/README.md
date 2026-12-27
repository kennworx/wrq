# CI pool placement and inline CA delivery

Bounded protocol model of manager-owned Forgejo CI provisioning, inline CA
certificate and registration secret delivery, runner-local engine socket
translation, and unpinned CI job spreading across pool hosts (`pve1`, `pve2`,
`pve3`).

| Invariant | Checked contract |
| --- | --- |
| `inv_ci_unpinned` | Any CI job with manager-delivered inline `registration_bytes` (or named `registration_secret`) has `pinnedHost == "none"`, even with custom `docker_socket` or `ca_file`. |
| `inv_no_missing_host_files` | Every running CI job has its required credentials, CA certificate (inline or host-local), and runner-local engine socket, including on newly joined hosts (`pve3`) with no local `ca.crt`. |
| `inv_spreads_to_idle_hosts` | A CI job is never placed on a busy host while an idle eligible host is available. |
| `inv_bounded_capacity` | Every host stays within `0..=CAP[h]`. |

## Counterpart mapping

| Quint action or rule | Implementation counterpart |
| --- | --- |
| `joinHost` | `sync_registered_runners` (`crates/wrq-coordinator/src/cluster/pool_service.rs`) |
| `provisionCi` | `ci_job_request` + `CiJobRequest::requires_settings_host` (`crates/wrq-coordinator/src/forge/forgejo_job.rs`) |
| `admitJob` | `Pool::admit_next` (`crates/wrq-core/src/cluster/pool.rs`) + runner-local socket & inline CA materialization (`crates/wrq-coordinator/src/core/service.rs`, `crates/wrq-runner/src/engine/container_api_proxy.rs`) |

Run `just models-check` for typechecking, fixed-seed simulation, and four
directed traces (`quint test models/ci-pool-placement/ci-pool-placement.qnt --backend=typescript`).
