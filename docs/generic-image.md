# Generic job image: tools probes

## Using the shared tools volume

wrq mounts the host's shared, read-write `wrq-tools` volume at `/opt/wrq/tools`.
A `wrq run` job opts in with `tools = true`, and Forgejo CI receives it through the
one-job configuration. See [tools volume isolation](tools-volume-isolation.md) for the
project paths, entry commands and rollout.

wrq's own `clippy`, `test` and `gate` jobs use `wrq-job:current` and `tools = true`
in `.wrq.toml`. Their entry runs `wrq-tools-install` before the recipe, so Rust,
nextest, coverage tools and the other project tools come from wrq's `mise.lock`.
`just ci` submits those jobs to wrq; `WRQ_CI_VIA=script` is refused for all three.
The image and pin commands still use `ci-run.sh`, not the retired job route. The Manager's
pve smoke lists cover [clippy (!613)](https://git.pve.local/sergey/wrq/pulls/613),
[test (!615)](https://git.pve.local/sergey/wrq/pulls/615), and the
[gate (!636)](https://git.pve.local/sergey/wrq/pulls/636); see their smoke sections for
alias, shared-volume, cold/warm and job-result checks.

`.forgejo/ci-image/Dockerfile` remains for the Forgejo CI cutover. Remove it
when the Forgejo smoke workflow uses the generic image; that workflow still needs
the owner's runner registration and secrets (task 3.2).

A per-namespace lock (`/opt/wrq/tools/projects/<project>/.install.lock`) serialises installs and completion-record verification within each project, including on a warm
run, with bounded lock-wait and install timeouts so one stalled download cannot block unrelated projects or hang indefinitely. The fixed download allowlist covers `npm:playwright-core` Chromium and
`npm:@informalsystems/quint`'s Rust evaluator, and wrq's prebuilt GitHub releases of
cargo-nextest, cargo-llvm-cov, cargo-crap, sccache and just, plus every locked Rust toolchain.
The `nightly-2026-11-23` pin also requires rustfmt for ruex's `contract-write`. The allowlist also covers the pinned
Node runtime and wrq's OpenSpec and TypeSpec packages: checks verify Node and npm executables,
package names and versions, and the OpenSpec and TypeSpec compiler executable links. Rust
verification runs version and target compilation probes. A failed component probe invalidates
its record and names the partial toolchain without replacing it.
Release verification checks for a nonempty executable in the locked install directory. Their
completion records are written atomically only after checking the download. A failed check removes the record, affected
download and tool install, reinstalls that locked tool, and verifies it again. After a cold
install each locked tool outside the allowlist gets one warning: any postinstall download is
not covered by a record.
`WRQ_TOOLS_MAX_BYTES` comes from the host's `[tools] max_size` (default 40 GiB): a cold install
or reinstall is refused when the volume already exceeds it; a warm run is not measured.

### Local timing and concurrency

On local Docker (2026-11-23), `sh just/tests/tools-image-acceptance-test.sh` ran the image built
on pve (`wrq-job:2026.4.0-4068b65c9fab`). Each round used a fresh named volume, a node 22.14.0
lock and a postinstall that downloads `https://example.com`. A standalone cold run used one
fresh volume; two simultaneous cold jobs then used another, followed by a warm job. Times are
inside the containers in milliseconds, including lock waiting but excluding container startup:

| Round | Cold | Concurrent first | Concurrent second | Warm |
| --- | ---: | ---: | ---: | ---: |
| 1 | 35,679 | 33,866 | 33,868 | 139 |
| 2 | 41,768 | 37,075 | 37,062 | 138 |
| 3 | 29,267 | 32,696 | 32,693 | 140 |

Each pair exited 0, exactly one logged installation and the other logged waiting for the lock;
the warm job logged no install. The probe initialises the empty Docker volume mount before the
pair (Docker's simultaneous volume population otherwise raced), but installs nothing there.
These numbers are this small lock and network, not the times for wrq's or ruex's locks.

### Pending pve acceptance (Manager)

| Verified on pve | Date | Who |
| --- | --- | --- |
| Pending | | |

After deploying a runner with the volume support and this image, the Manager chooses a safe
empty-volume window (dropping `wrq-tools` affects all projects). From this checkout:

1. In two terminals start `wrq run -f just/tests/tools-smoke/job.toml tools-smoke` at the
   same time. The Manager owns the decision to run the pair and to empty the live volume.
2. While they run, record `docker --context pve volume inspect wrq-tools` and read-only
   `docker --context pve inspect <job-container-id>` for each job's mount and environment;
   use `wrq status --all` for times and retain both job logs. Confirm one log says it is
   waiting for the install lock, both pass and the volume is the same.
3. Run `wrq run -f just/tests/tools-smoke/job.toml tools-smoke` once more against the warm
   volume. Retain its log and timing and confirm it installs nothing. Record the date,
   verifier, job IDs and cold/warm times in the table above.

Task 2.1 of [the generic image change](../openspec/changes/generic-job-image/tasks.md)
checks assumptions before implementing the install script. These results are specific to
mise 2026.4.0 and the tested node backend, not a guarantee for every backend.

## Incomplete installs (a, b)

On local Docker host `orca`, built `docker/job.Dockerfile` with the values in
`just/deps/mise.version`, `mise.sha256` and `node.version` as `wrq-441-probe:local`.
These historical probes (`sh just/tests/tools-install-test.sh`) require a **legacy** image:
its fake mise and volume fixtures expect the old root layout. Set `IMAGE` only to a legacy tag.
For the namespaced candidate, the gate runs `just/tests/tools-namespace-mise-test.sh` with
pinned mise and a disposable volume tree. The Rust image smoke fixture uses the namespaced
entry; build `just/tests/rust-tools-smoke/Dockerfile` with `TOOLS_SMOKE_IMAGE` set to the
candidate tag before changing `wrq-job:current`.
It creates a lock for node 22.14.0, kills `mise install --locked` at the marker,
checks mise reports it uninstalled, creates the install directory with a sentinel, and retries.
The significant output was:

```text
marker: /work/cache/node/22.14.0/incomplete
marker survives kill
mise node@22.14.0 ✓ installed
locked retry replaced half install and removed marker
```

The marker is in `MISE_CACHE_DIR`, not `MISE_STATE_DIR`. The locked retry removed
the sentinel and installed node without separate cleanup. This does not establish
how other backends or a killed postinstall behave. Clearing mise's cache also deletes
the incomplete markers, so it must not be cleared before recovery.

## Named-volume lock (e)

On pve's Podman, `wrq submit -f tmp/441-job.toml flock` submitted job
`9f0799bf88ef46b88b808e0f6d0e9188`, using `wrq-job:current` and the two-service
fixture now at `just/tests/tools-flock-compose.yml`. `wrq wait` reported:

```text
pve-volume-flock-excludes
wrq: job 9f0799bf88ef46b88b808e0f6d0e9188 passed (exit 0)
```

The holder takes a lock on a shared named volume before the job tries a nonblocking
lock; the job releases the holder and then takes the lock itself. To repeat via wrq,
run `sh just/tests/tools-install-test.sh pve-flock`, which submits the committed
job fixture via `wrq run` and checks for the expected output.

## Warm query and postinstall (c, d)

On local Docker, `sh just/tests/tools-install-test.sh` also runs
`mise install --locked --dry-run-code` before install, with the incomplete marker,
then after a complete node install. It exits nonzero for both missing and incomplete
node and zero for installed node. Its output includes:

```text
mise node@22.14.0 ⇢ would install
mise all tools are installed
warm locked query passed
```

This checks only tool completeness, not download completeness. A separate fresh node
install uses a tool `postinstall` held on a FIFO as a simulated download; the probe
kills mise during the hook and asks mise again:

```text
postinstall marker absent
mise all tools are installed
killed postinstall still reports installed
```

The hook is outside mise's incomplete marker, so a separate durable verified download
record is needed for the warm path and cancellation recovery. This probe does not test
a real Chromium or Quint download. The owner requires `QUINT_HOME` among the fixed
volume directories.

## Download identities

On Linux, `@informalsystems/quint` 0.34.0's `getRustEvaluatorPath` downloaded
`v0.8.0` into an empty `QUINT_HOME`: the sole remaining file was the nonempty
executable `rust-evaluator-v0.8.0/quint_evaluator` (2,200,712 bytes). The package's
`binaryManager.js` chooses `QUINT_EVALUATOR_VERSION = 'v0.8.0'`; no separate
version or hash marker was left. This is one release's observed layout, not a
checksum or proof of an uncorrupted binary.

The `playwright-core` 1.56.1 npm package's `browsers.json` maps Chromium to
revision `1194`; its registry code chooses `chromium-1194` and writes an empty
`INSTALLATION_COMPLETE` after extraction. This is source inspection, not a real
Chromium download. `sh just/tests/tools-install-test.sh download-shapes` checks fake
files with these layouts, including a missing marker; it does not test the future
installer or recovery. Task 2.4 tests those behaviours.

## Runner options (f)

On local Docker, `sh just/tests/tools-install-test.sh runner-options` builds the
service fixture and runs pinned `code.forgejo.org/forgejo/runner:13.2.0` with
`exec --container-opts '-v <fresh-volume>:/probe -e PROBE_VALUE=yes'`. The service
requires the environment value and writes a file to the volume; the job requires
both the value and that file. Its output included:

```text
| runner-options-ok
🏁 Job succeeded
```

This establishes `exec --container-opts` for both containers, not the real one-job
`container.options` route or `valid_volumes`. The manager's first pve smoke after
2.3 must inspect the task and service containers' mounts read-only. already
decides the generated config must add the tools volume to `valid_volumes` alongside
the CA and configured entries; task 2.3 tests that config.
