# Walking-skeleton acceptance checks

 defines the checks. Checks 1 to 3
are named `docker_acceptance_1`, `docker_acceptance_2` and `docker_acceptance_3`
in the workspace tests. They run in `just gate`'s instrumented workspace run;
no optional flag or ignored tests hide them. Agents run these groups through CI:

```sh
just ci test 'test(docker_acceptance_)'
```

The owner's local nextest command remains:

```sh
cargo nextest run --workspace -E 'test(docker_acceptance_)'
```

Use a local Linux Docker daemon or Docker Desktop on the Mac, Compose >=2.24.4,
GNU `timeout` on PATH, at least three Docker CPUs (ids 0, 1 and 2), and enough
memory for concurrent tests. Network access to pull `alpine:3.20` is required if
the image is absent; a failed pull is a prerequisite failure. Each fixture has
a unique host label and stores scratch under `./tmp/`. Direct local runs use the
current daemon. [CI on pve](../just/README.md) mounts the rootless Podman socket
and adds a run label to every test-created resource for cleanup. This exercises
checks 1 to 3 without deploying wrq or running check 4.

macOS does not ship `timeout`. Install Homebrew coreutils and put its unprefixed
commands on PATH for the runner, client and tests:

```sh
brew install coreutils
export PATH="$(brew --prefix coreutils)/libexec/gnubin:$PATH"
timeout 10 docker info
docker pull alpine:3.20
```

Portability audit:

| Use | Linux and macOS treatment |
| --- | --- |
| Runner boot identity | Linux keeps `/proc/sys/kernel/random/boot_id`; macOS uses `sysctl -n kern.bootsessionuuid`, a boot-scoped UUID independent of calendar-clock corrections. Apple's [XNU sysctl source](https://github.com/apple-oss-distributions/xnu/blob/xnu-11417.140.69/bsd/kern/kern_sysctl.c#L2701) exposes it read-only; `kern.boottime` changes with clock corrections and cannot identify a boot. |
| Runner disk floor | `df -Pk` on both hosts; available 1024-byte blocks are column four on the last line. GNU `-B1 --output=avail` is removed. |
| GNU `timeout` | Required by runner Docker/log/disk commands, client Git/transport calls and Docker test helpers. The macOS boot-identity call uses it too. |
| `/proc/sys` in the ruex CI fixture | A comment describing Linux containers in the upstream fixture; not a host filesystem access. |
| `/dev/zero`, `head -c`, `tail`, `tr`, `sleep` in Docker tests | Executed inside Alpine Linux containers on both hosts. |
| Unix sockets, symlinks and signals | Used by coordinator/client tests and supported on both host platforms. |
| `justfile` shell tools | `sed -nE`, `find`, `head`, `sort`, `awk`, `wc` and `grep` use forms supported by GNU and macOS tools. Apple's [find manual](https://github.com/apple-oss-distributions/shell_cmds/blob/main/find/find.1) documents `-not`, `-maxdepth`, `-delete` and `-size +30k`. `jq` and Bash are required by the gate. |
| `systemctl`, `loginctl`, `/run/user` in pve notes | Deliberately Linux-only deployment instructions, separate from local Docker acceptance. |

| Check | Gate tests | Evidence |
| --- | --- | --- |
| 1: pinning and limits | `wrq-runner/tests/docker_acceptance.rs`: `docker_acceptance_1_pinning_sidecars_and_memory_limits` | Inspect concurrent main/sidecar containers' cpusets, CPU quotas and memory against the job's quota and ledger admissions; a container waits when general CPUs are saturated. |
| 2: outcomes and exit codes | `wrq-cli/tests/client.rs`: the `docker_acceptance_2_*` tests | Actual passed, failed (23), oom (137), timeout (124), cancelled (130), start error (70), stderr explanations and replay; SIGINT of `run`, SIGTERM of `wait`; labelled containers, networks and per-run volumes absent after settling. |
| 3: queue rules | `wrq-runner/tests/docker_acceptance.rs`: `docker_acceptance_3_queue_priority_and_fifo`, `docker_acceptance_3_skip_lending_and_memory` and `docker_acceptance_3_lending_obeys_cpu_sets` | Twelve queued short jobs in priority/FIFO order; smaller skips blocked bigger, equal/bigger cannot skip memory-blocked smaller; with container lending disabled containers wait for general CPUs; TLA/Quint may borrow general CPUs, a waiting general job prevents lending, and big never borrows. |

The queue fixtures use the production `Ledger` to admit real container attempts,
release each through a file in its container, poll it to completion, and return
resources to the ledger only after cleanup. TLA-sized requests exercise the pure
ledger's existing lending rules using container fixtures, without adding TLA
execution. The earlier pure ledger/compose tests and Docker runner/client tests
remain in the gate; these groups add cross-component evidence rather than repeat
all their cases. The existing pve-layout test parses the actual example config.

Check 4 and deployment remain manual on.
See [pve operator notes](pve-operator.md) for preparation; automated Docker checks
do not claim a successful rootless Podman deployment.

 adds an automated
[ruex-shaped database job](ruex-shaped.md) to the same gate: real PostgreSQL,
ordinary and privileged execution, copied output, inspected limits and cleanup.
This runs the independent example, without accessing the ruex repository.
