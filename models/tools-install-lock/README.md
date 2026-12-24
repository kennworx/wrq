# Tools install per-namespace locking and bounded timeouts

Bounded protocol model of `docker/job-image/wrq-tools-install` per-namespace
locking (`$namespace/.install.lock`), bounded lock wait
(`WRQ_TOOLS_LOCK_TIMEOUT_SECS`), bounded install attempt timeout
(`WRQ_TOOLS_INSTALL_TIMEOUT_SECS`), stalled downloads, and Rust entry
restoration (`guarded_mise` `TERM` trap).

Models two project namespaces (`1`, `2`) and three jobs (`1`, `2` in namespace
`1`; `3` in namespace `2`).

| Invariant | Checked contract |
| --- | --- |
| `inv_mutual_exclusion` | At most one job holds a given namespace's install lock at any time. |
| `inv_namespace_isolation` | A stalled or active install in namespace `1` never holds namespace `2`'s lock or blocks namespace `2`'s jobs. |
| `inv_bounded_hold` | No installing job holds a namespace lock past `INSTALL_TIMEOUT` ticks. |
| `inv_bounded_wait` | No waiting job blocks on a namespace lock past `LOCK_TIMEOUT` ticks. |
| `inv_rust_entries_restored` | Whenever a namespace lock is free, its public Rust entries are intact (restored on normal completion or timeout). |

## Counterpart mapping

| Quint action or rule | Implementation counterpart |
| --- | --- |
| `startOrWait` / `acquireWaiting` | `flock -n 9` / `flock -w "$lock_timeout" 9` on `$namespace/.install.lock` (`docker/job-image/wrq-tools-install`) |
| `timeoutWait` | `flock -w "$lock_timeout" 9` failing with exit `75` (`docker/job-image/wrq-tools-install`) |
| `timeoutInstall` | `timeout --signal=TERM --kill-after=15 "$install_timeout" mise ...` + `guarded_mise` `TERM`/`EXIT` trap restoring Rust entries (`docker/job-image/wrq-tools-install`) |

Run `just models-check` for typechecking, fixed-seed simulation, and five
directed traces (`quint test models/tools-install-lock/tools-install-lock.qnt --backend=typescript`).
