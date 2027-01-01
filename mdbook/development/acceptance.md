# Acceptance checks

The `docker_acceptance_` tests run in the regular gate. Despite their names,
they use a simulated container engine. They exercise the production scheduler,
runner and client without pulling images or deploying wrq. Run just these tests
from the repository root:

```sh
cargo nextest run --workspace -E 'test(docker_acceptance_)'
```

To submit the same selection to a configured wrq manager, use:

```sh
just ci test 'test(docker_acceptance_)'
```

## What the gate checks

| Test group | What to look for |
| --- | --- |
| `docker_acceptance_1` | The job and sidecar use the admitted CPU set, CPU quota and memory limit. A second job waits while the general CPUs are busy. |
| `docker_acceptance_2` | The client preserves output, stderr, replay and exit codes for success (0), failure (23), a memory kill (137), timeout (124), cancellation (130) and start error (70). An ordinary exit 137 does not trigger advice to raise the memory limit. |
| `docker_acceptance_3` | Six queued jobs run in priority order, FIFO within each priority. Smaller jobs can pass a blocked larger job. Equal or larger jobs cannot pass a smaller job blocked on memory. Borrowing respects the configured CPU sets. |

The runner fixtures in `crates/wrq-runner/tests/docker_acceptance.rs` use the
ledger to admit attempts. Each attempt waits for a release file. The fixture
polls for completion and returns resources to the ledger only after cleanup.
A container stands in for a model checker when exercising lending rules.

The client fixtures in `crates/wrq-cli/tests/client/job_contracts.rs` also
check that interrupting `wrq run` cancels the job, while terminating `wrq wait`
leaves it running. They check that labelled containers, networks and per-run
volumes disappear after the job settles.

## Job control refusals

The [control refusal inventory](../using/job-control-ownership.md#control-refusal-inventory)
lists common errors. The HTTP and exec tests compare successful replies and
refusals. Some state checks assert that the command failed, not its exact
wording. These tests do not establish that a worktree path is authenticated.

Follow the evidence links in [Who can control jobs](../using/job-control-ownership.md)
and [Foreground lease and reconnect](../using/cli-commands.md#foreground-lease-and-reconnect).
Each link points to the test for that rule, including the HTTP and exec cases.

Run `just anchr-check` to check the links. A valid link alone does not mean
the test ran. To see the outcomes, pass a JUnit file or a directory of reports
to `just mdbook tmp/mdbook path/to/reports`. For example, `just test --profile ci`
writes `target/nextest/ci/junit.xml`.

The book build uses Python 3 to match Rust module names to source files in a
temporary copy of the reports. The original reports stay unchanged. A missing
result is not a pass. Real-engine tests need a separate run.

## What blocks a main build

The [main workflow](https://github.com/martynovs/wrq/blob/main/.github/workflows/gate-main.yml)
runs the ordinary gate and E2E in parallel. The manager admits E2E once,
with 8 CPUs, 8 GiB and priority `200`. The [KVM runner](../operating/github-ci-launch-and-claim.md#running-the-e2e-vm)
boots the guest directly. Its job shows the VM's CPU, memory and result.
The `gate/main` status requires both jobs to pass.

When qualifying a listener image, check its masked log bridge in both JIT
and reusable registration modes. Look for `e2e: selected` in the running
job's log and again in `wrq wait --replay <id>` after the runner exits.
Listener startup messages alone do not prove that step output reached wrq.

The extended job compares the Linux gate's exclusions with `just/deps/e2e-tests`.
It runs the outage, memory, latency and replay checks before booting the guest.
The guest runs the Docker and rootless Podman tests, including a nested ordinary
gate. The memory test starts `scenario` itself. The real GCE check needs a
separate cloud project and credentials and is **not** counted as a CI pass.

## Tests on a real engine

Use `wrq run --no-cache e2e -- ci` to reproduce the extended checks.
Run `wrq run e2e` to boot a disposable Linux VM with cgroup v2. The job
builds the tests before boot. Inside the VM, rootless Podman runs the shared
CPU quota test. Docker runs the disk-write, kernel OOM, privileged Compose
and full gate tests. Neither engine uses the job host's socket. The job fails
if a proof is missing, skipped or fails. The GCE test is separate.

To run one proof, use `wrq run e2e -- quota`. The other choices are `writes`,
`oom`, `privileged` and `gate`. Each run starts a fresh VM. Only the Compose
test starts a privileged container, and it does so inside the guest.

The job requests 8 CPUs and 8 GiB on Linux AMD64. The guest uses 6.5 GiB
of RAM and a sparse 160 GiB disk. It enables swap only for the gate, after
the kernel OOM test.

`--no-cache` bypasses saved job results, not build caches. On the same
host the outer build reuses `wrq-tools`, the Cargo registry and sccache.
A separate sparse disk in `e2e-gate-cache` holds only the nested gate's
tools, Cargo registry, sccache and pnpm store. It grows as needed up to
96 GiB. If another VM is using it, the concurrent gate runs cold.
Neither the checkout nor `target/` persists.

Give the runner account read and write access to `/dev/kvm` for hardware
acceleration. On hosts without that device, use `wrq run e2e-tcg -- oom`
or substitute another proof name. This job omits the device and runs the
same guest under software emulation, which can exceed the gate deadline.
The guest uses a copy of the host's promoted job image and downloads its
own dependencies.

To run selected tests locally, use `just e2e` instead.

The `e2e` profile is separate from the gate. Use a disposable Docker daemon
with Compose 2.24.4 or newer. The [database example](../using/compose-db.md)
needs CPU IDs 0 and 1, permission to run a privileged test container and access
to `mirror.gcr.io` for a cold pull. Install the project tools, including Node
and nextest, and make GNU `timeout` available on `PATH`.

On macOS, install GNU coreutils and put its unprefixed commands first:

```sh
brew install coreutils
export PATH="$(brew --prefix coreutils)/libexec/gnubin:$PATH"
```

Set `WRQ_TEST_DOCKER_CONTEXT` to an existing context for the disposable daemon.
The Docker context configured for wrq must also be inspectable. The two must
point to different engines. Check the endpoints yourself: two SSH names or
socket paths can reach the same daemon.

```sh
export WRQ_TEST_DOCKER_CONTEXT=disposable
timeout 10 docker --context "$WRQ_TEST_DOCKER_CONTEXT" info
just e2e -E 'test(compose_db)'
```

For the full gate alone, set `WRQ_BIND_GATE_TREE` to a disposable copy of
this checkout and run `just e2e --run-ignored only -E 'test(docker_wrq_gate)'`.
The shared CPU quota proof requires a separate rootless Podman context,
`WRQ_E2E_CPU_QUOTA=1` and `WRQ_E2E_QUOTA_CPUS` listing at least three
available CPU IDs separated by commas. With these settings, `just e2e
--run-ignored only` selects only the quota proof. Use `wrq run e2e -- quota`
to provision that environment automatically.

`just e2e` clears `DOCKER_HOST`, selects the test context, and labels resources
so it can report and remove leaks. A `skip:` message means the tests did not
run, even if the command exited successfully. The wrapper skips an unnamed
context or one it cannot distinguish from the configured wrq context or runner
socket. Running nextest directly does not set up these safeguards.

## Host portability

| Operation | Linux and macOS |
| --- | --- |
| Boot identity | Linux reads `/proc/sys/kernel/random/boot_id`. macOS reads `sysctl -n kern.bootsessionuuid`, a [read-only boot identifier](https://github.com/apple-oss-distributions/xnu/blob/xnu-11417.140.69/bsd/kern/kern_sysctl.c#L2701). Unlike `kern.boottime`, it is independent of clock corrections. |
| Disk space | `df -Pk` reports available 1024-byte blocks in column four of the last line. |
| Command deadlines | GNU `timeout` bounds runner Docker, log and disk commands, client Git and transport calls, Docker test helpers and the macOS boot identity query. |
| Container commands | The tests use `/dev/zero`, `head -c`, `tail`, `tr` and `sleep` inside Linux containers on either host. |
| Manager and client | Both host platforms support the Unix sockets, symlinks and signals used in the tests. |
| Shell tools | The gate needs Bash and `jq`. The justfile uses forms of `sed`, `find`, `head`, `sort`, `awk`, `wc` and `grep` supported on both hosts. See Apple's [find manual](https://github.com/apple-oss-distributions/shell_cmds/blob/main/find/find.1). |
