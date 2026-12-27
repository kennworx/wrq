# CI on pve

Agents run `just ci clippy`, `just ci gate`, and `just ci test '<filterset>'`.
The root `just test`, `just clippy` and `just gate` remain local shortcuts for the
owner. `just ci` needs Docker (with Compose), just and the Mac's standard shell
tools; the generic image supplies jq and GNU timeout, while Rust and the project tools come from the shared volume.

`just/` holds the justfiles and this README; below it `scripts/` has the shell scripts, `lib/` their `jq`, `awk` and
JavaScript helpers, `tests/` the `*-test.sh` scripts and their fakes (`ci-output-cases/`), `deps/` the pin files and `docker/` the Dockerfile of `just dev`.

The generic job image pin is `just/deps/job-image`: it lists the image name, tag and all content inputs. After changing an input, run `bash just/scripts/ci-pins.sh --update-job-image-tag`, then follow the [job image rollout](../docs/pve-operator.md#roll-out-the-generic-job-image): `just ci image --build-only` builds the content tag on the configured Docker host without moving `wrq-job:current`. Existing content tags are never overwritten. `just ci pins` checks the derived tag and explicit `wrq-job` references against the alias, and checks the alias on the host when the image exists. The image contains mise, Node LTS for the checkout action, and Debian system packages; project tools are installed separately.

Inspect a wrq-built image's version with `docker image inspect --format '{{ index.Config.Labels "wrq.version" }}' IMAGE`. Image builds use the running runner's version; set `WRQ_IMAGE_VERSION` when building before a runner exists. Images merely named by host config or job files remain their tenants' images; step B will protect images named by host config as needed, even when unlabelled. Images built by jobs are job-scoped and swept by the retention pass; step C will list any that outlive their runner as orphans.

wrq's jobs use `wrq-job:current` and install the tools from `mise.toml` and `mise.lock`
on the shared tools volume before running. The pins check requires the image's mise to match
`just/deps/mise.version` and runs `mise lock --check`; an older image must be rolled out first.

`just runner-image <tag>` builds the runner directly on the configured host. Its build
stage uses the pinned Rust image (`just/deps/runner-rust-image`), and its runtime stage
uses the pinned Debian trixie-slim image (`just/deps/runner-runtime-image`), adding git,
jq, CA certificates, and the pinned Docker CLI and Compose from `just/deps/runner-docker-image`.
`just runner-deploy` uses this build before placing a version.

Before a deploy, optionally run `just runner-image-smoke`. It submits the committed `HEAD`
(not local edits or untracked files) and prints a job id. It uses the same runner Dockerfile,
base pins and full build SHA as `runner-image`, with the build cache disabled. Use
`wrq wait <id>` for the verdict, or the job page for build output and timing. The runtime check
runs the release binary, checks the built UI and compares the installed manifest against the
binary's reported version and compatibility facts. Failed build or smoke commands stay in the job log.
The job mounts no daemon socket or runner volume and publishes no deploy tag. It never switches
the runner or updates `wrq-job:current` and is not part of `just ci gate`.

wrq tears down the Compose resources and handles the final image as a prepared job image. The web
and release build stages carry `wrq.runner.build=runner-image-smoke-<job-id>`, but are not marked
`wrq.managed=true`: an in-flight build can still need an untagged stage, so the managed dangling
image sweep must not collect it. If the engine leaves stage images, after the build has settled an
operator can list candidates with `docker image ls --all --filter label=wrq.runner.build=runner-image-smoke-<job-id>`
on the build host. Re-inspect each candidate by ID, confirm that exact marker and that the image is
untagged and unused, then use `docker image rm --no-prune <id>` without force. Do not remove shared
base images or other jobs' images. If listing or inspection times out, leave the images alone.

| Setting | Default | Meaning |
| --- | --- | --- |
| `WRQ_CI_DOCKER_CONTEXT` | the `wrq` context | Deprecated alias of `WRQ_CONTEXT`. The Docker host for image builds and recipes is the client config's `context` (`wrq config set context NAME`, default `pve`) |
| `WRQ_CI_CPUS` | `4` | Positive whole CPU cap for an image build |
| `WRQ_CI_CPUSET` | `16-31` | CPU list for the image build: pve's `general` ids |
| `WRQ_CI_MEMORY` | `8g` | Image build memory cap |
| `WRQ_CI_VIA` | `auto` | How `gate`, `test` and `clippy` run: `auto` probes the coordinator, `wrq` runs without a probe, and `script` is refused (see "As wrq jobs") |
| `WRQ_CI_PROBE_SECS` | `30` | Positive seconds `auto` waits for each `wrq ls` probe; a connection failure or timeout is retried once |
| `WRQ_BIN` | none | Path of the `wrq` client for `WRQ_CI_VIA`; else `wrq` on `PATH`, else `./tmp/wrq`, else built into `./tmp/wrq` |
| `WRQ_CI_SELF_UPDATE` | none | `1` makes `auto` run `wrq self-update` when the client's protocol is not the runner's, then probe once more |

The checkout is uploaded under `.dockerignore`, including untracked sources;
remote Docker never bind-mounts the Mac checkout. Each job has its own Compose project;
wrq labels and cleans its containers, networks, temporary volumes and built images.

Two volumes persist, and they are not wrq's: `cargo-registry` and `sccache` are the
Docker host's shared caches, which other tenants (ruex's CI) use too. A run mounts them
as `external` volumes, creates them by name when missing (`docker volume create`
leaves an existing one as it is) and never labels, resizes or removes them.
`SCCACHE_CACHE_SIZE` is `40G`, the cap ruex's CI jobs set on the same cache (read from
a running ruex job on pve, 2026-11-16); never set it lower, since sccache evicts down
to the cap of whichever tenant runs, and leave it unset if that cap is ever unknown.
The `wrq-tools` volume used by jobs is wrq-owned and persistent; `just docker-clean` leaves it alone. The owner can drop it with `docker volume rm wrq-tools` when no container mounts it. Cargo's target directory is a disposable per-attempt volume: with `[storage] scratch_dir` configured it is backed by that host directory, otherwise by the container daemon's default volume storage. It is removed with the attempt, so a job builds from a **cold target
directory** and repeated builds rely on sccache for speed (a rebuild of unchanged crates is
a cache hit, not free). The cost is measured in the Merge Request; if gate time
grows a lot, do not bring back a persistent target volume. Two jobs from one checkout may
overlap when wrq admits them. Cleanup supports both Docker and Podman daemons.

**No test of a recipe reaches a Docker.** The recipe's container (the `job` service of `clippy.yml`) mounts no
socket, its `DOCKER_HOST` is `tcp://127.0.0.1:1`, which nothing answers, and the image has no `docker` on `PATH`;
the tests run the fake Docker of `wrq-fake-docker` (see `AGENTS.md`). No privileged or nested daemon is used.

## The e2e set

The few tests that need a real Docker are the `e2e` set: a module whose name starts with `e2e`, in a file whose name
has `e2e` in it. `.config/nextest.toml` leaves them out of every run with its default filter (nextest intersects an `-E`
with it, so `just ci test 'test(oom)'` cannot pick one), and its `e2e` profile takes only them. `just e2e`
(`just/scripts/e2e.sh`) runs that profile only when `WRQ_TEST_DOCKER_CONTEXT` names a disposable Docker context
other than the configured wrq context; otherwise it skips with a message. Naming the context is the operator's
assertion that it is disposable. A best-effort endpoint check refuses the configured wrq context's endpoint or
runner socket when they match after normalisation; aliases such as different SSH names may still reach production.
It unsets `DOCKER_HOST`, sets
`DOCKER_CONTEXT` to that disposable context, puts the labelling shim
(`just/scripts/ci-docker.sh`, the real client under it in `WRQ_CI_DOCKER_REAL`) first on `PATH` so that everything a
test creates carries the run's `wrq.ci.run`, and ends with `ci-leaks.sh`, which fails naming what the tests left and
removes it. Arguments go to nextest: `just e2e -E 'test(quint)'`; `just e2e --run-ignored all` adds the ignored proof that
runs a whole gate as a job. The tests use `mirror.gcr.io/library/alpine:3.20` instead of Docker Hub. The dogfood
clippy test runs wrq's generic job file (`docker.compose/clippy.yml`, `tools = true`) and needs `wrq-job:current` on the
local Docker; the Compose-config proof reads the same file. `bash just/tests/e2e-legacy-ci-test.sh` keeps wrq's retired CI
image files out of the e2e tests. `bash just/tests/e2e-test.sh` checks the script against a fake Docker.

The separate `just e2e-rust-components /path/to/ruex/mise.lock` check needs real Rust toolchains, not Docker.
It is required before promoting a generic job image. It reads both gate checkouts' locks, installs their
Rust toolchains in a disposable tools directory and exercises the probe without the shared tools volume.
`bash just/tests/e2e-candidate-image-test.sh` checks the wrq gate's candidate override with Compose config;
it does not contact a Docker daemon.

## Overlapping runs

A Docker-backed test names only its own resources: every runner `host` it starts is unique (the tempdir's name), and every
`docker` listing or removal it makes filters on that host (`label=wrq.host=<host>`) as well as on a job id, which is the same
text in every run when it comes from a content id or a fixed name.

## The same recipes as jobs

The root `.wrq.toml` declares `clippy`, `test` and `gate` as container jobs, all using
`docker.compose/clippy.yml` and the shared tools volume. `wrq run gate` runs what `just ci gate` runs under
wrq's queue; `just ci` uses these jobs when a coordinator answers (see "As wrq jobs").
`wrq run test -- 'test(name)'` appends the nextest filterset after `-E` (it is required: `all` selects every test).
The jobs' `volumes` are the two shared caches, which wrq creates when missing. Their output keeps the step markers below.

## As wrq jobs

`just ci gate`, `just ci test '<filterset>'` and `just ci clippy` go through `just/scripts/ci-via.sh`, which runs the recipe as
`wrq run <recipe> [-- <filterset>]` (the jobs above):

| `WRQ_CI_VIA` | Behaviour |
| --- | --- |
| `auto` (default) | wrq when `wrq version` runs (the client is built into `tmp/wrq` when there is none) and `wrq ls` succeeds within `WRQ_CI_PROBE_SECS`; otherwise **nothing runs**: connection failures and timeouts are retried once, then exit 69; a timeout names the probe, its limit and elapsed time rather than claiming the coordinator is down. A coordinator that answers with another protocol (`wrq ls` exits 64 with `protocol mismatch`) is not "not answering": exit 64 and "wrq answers on <context> but speaks another protocol: <the client's message>; redeploy the runner from this checkout (`just runner-deploy`) or use a client of the runner's protocol (`WRQ_BIN`), which `wrq self-update` fetches from the runner (`WRQ_CI_SELF_UPDATE=1` runs it here)"; any other failure of the probe prints the command's own output and its exit code |
| `script` | refused for gate, test and clippy with exit 64 |
| `wrq` | always `wrq run`; a missing client is an error, and a coordinator that is down fails the run (`wrq` waits out its own reconnect grace, `WRQ_RECONNECT_SECS`, 600 s by default, first), so a broken wrq is seen |

**CI never bypasses the queue.** With the coordinator down, `auto` has no fallback. `image` and `pins` still use `ci-run.sh`; it refuses direct gate, test and clippy requests. `tmp/ci-<recipe>.log` holds the whole output, the
terminal shows the same step report, and the exit code is the recipe's; the `wrq:` progress lines are in the log only, and an
interrupt cancels the wrq job (exit 130, as `wrq run` does).

The job file decides the CPUs, memory and timeout (4 CPUs, 8 GiB, 30m, 45m and 1h); admission is wrq's ledger. `WRQ_CI_CPUS`, `WRQ_CI_MEMORY` and `WRQ_CI_CPUSET` apply to image builds, not these jobs. `wrq` reaches the coordinator
through the runner container on a Docker context: `WRQ_CONTEXT`, else `WRQ_CI_DOCKER_CONTEXT` (deprecated), else the `context` of `~/.config/wrq/config.toml` (`wrq config show`, default `pve`). The client's container is
`WRQ_RUNNER_CONTAINER`, else the file's `runner` (default `wrq-runner`); the recipes below do not read the file's `runner`, only the variable; `just runner-up`, `runner-down` and `runner-image` take the same variable for the name
they create (`WRQ_RUNNER_NAME` still works when it is unset), so a second runner on one Docker host is
`WRQ_RUNNER_CONTAINER=wrq-acceptance just runner-up`, with its own `WRQ_RUNNER_STATE_VOLUME` and `WRQ_RUNNER_CONFIG_VOLUME`.

`just runner-up` writes the runner as a Quadlet unit (`wrq-runner.container`, `Restart=always`) so it starts with the host, and prints the
commands to load it on the Podman host and start or restart the selected unit; `just runner-status` says whether it would start after a host restart, and
`just runner-down` stops a runner started by hand (a unit-managed one is stopped with `systemctl --user stop`); see
[the operator guide](../docs/pve-operator.md#how-the-runner-comes-back-after-a-host-restart).
When `[storage] scratch_dir` is configured, `runner-up` adds its same-path bind mount to the unit.
Applying a changed mount needs a unit restart; use [`just runner-restart`](../docs/pve-operator.md#guarded-runner-restart)
on the Podman host for a running unit. It holds admission and refuses active Forgejo one-jobs.
`runner-deploy` only switches the executable and cannot change mounts. Generating the unit requires Python 3.11 or newer.

`just runner-up` publishes the wrq page (the coordinator's port 8080) through Traefik only when `WRQ_RUNNER_HOST_NAME` is set,
e.g. `wrq.pve.local`: the container then joins the network `WRQ_RUNNER_NETWORK` (default `exposed`) and carries the Traefik labels
for an https router and an http-to-https redirect. The router name `WRQ_RUNNER_ROUTER` (default `wrq`) must be unique per runner.
The DNS record for the host name and the shared network must already exist; see [the operator guide](../docs/pve-operator.md#expose-the-page).

**The client.** `just/scripts/ci-via.sh` uses `WRQ_BIN`, else `wrq` on `PATH`, else `./tmp/wrq`. A machine that runs gates (a Worker's host,
the Mac) installs the runner's own client once, with `wrq install` or the command in [the operator guide](../docs/pve-operator.md) ("The client of a machine"),
and every Worktree on it uses that one, so no gate builds a client. When the runner's protocol moves on (a `just runner-deploy`), the first gate
that follows stops with exit 64 and "speaks another protocol"; run `wrq self-update`, or set `WRQ_CI_SELF_UPDATE=1` and the gate runs it itself
(the log says so) and goes on, never with a cargo build. With none of the three clients it builds the client from the
checkout, once: `cargo build --release -p wrq-cli` (the pinned toolchain of `rust-toolchain.toml`, the checkout's own `target/` or
`CARGO_TARGET_DIR`; the build's output is in `tmp/ci-<recipe>.log`), copied to `./tmp/wrq`. The build is a client of the Worker's or the
Mac's own machine, so it needs a Rust toolchain there and not Docker; the generic job image carries no `wrq`, which keeps the image and its pin
unchanged. `tmp/wrq` is then reused: after a change to the client, delete it (`rm tmp/wrq`) to build a fresh one, and `just tmp` removes it
too. A machine without a toolchain points `WRQ_BIN` at a binary built elsewhere, or `auto` stops with 69 (the log says why). A failed build
(not kept, so the next run builds again) does the same, and `WRQ_CI_VIA=wrq` fails with exit 1 instead. `WRQ_CI_VIA=script` never builds. `bash just/tests/ci-via-test.sh` checks the modes, the refusals and the build
with a fake `wrq` and a fake `cargo`, without Docker.

**Admission.** A `wrq run` job is admitted by wrq's ledger and the runner's host config (`cpus`, `memory`):
two gates started at once both run when the host has room for both, and the second waits in wrq's queue (on the page, `wrq ls`) when it has
not. A cancelled `just ci gate` (Ctrl-C, `timeout`) cancels its wrq job, and the runner removes the job's
containers, network and image.

**Limits on pve (owner's order, 2026-11-17).** pve's `wrq-runner` runs at most 3 jobs at a time, because ruex's own CI runs on the same host. So:

- One wrq job per Worker at a time: never start a second `just ci gate` (or `test`, `clippy`, `wrq run`) while one of yours runs.
- To check two gates at once, use exactly two jobs, and only when the page (`https://wrq.pve.local`) shows nothing else queued or running.
- Anything that submits many jobs submits them in batches of 3.
- Touch nothing of ruex's on pve (containers, networks, volumes), and start no second runner.

## Output

The complete output is `tmp/ci-<recipe>.log`. After one second a running command
prints `running, log...`. At completion the terminal shows each step's result
and summary, errors beneath a failed step, and the invocation's own result last.
Compiler diagnostics name the location and code, test diagnostics name the test
and panic, memory diagnostics retain `oom_kill`, and Docker faults remain visible.
Errors are capped at 80 per step; a long panic is joined into one bounded line.
TERM, INT and HUP reach the command group; the report still prints. An incomplete
nextest count fails even when nextest exits zero. A filter selecting zero tests
also fails.

## Steps

`ci-step.sh` writes ruex's `[step <depth> <name>: started]` and result markers.
The report reads depth 1. `compile-and-test` splits into compilation and tests
at nextest's Starting line, retaining test counts, the slowest test/time and the number of tests over the 5 s and 10 s limits
(`slow-tests.sh` writes the list of them at the end of the step). The gate runs nextest's `limits` profile: tests are reported slow after 5 s and terminated after 10 s.
The entry merges stdout and stderr before running a recipe so Docker cannot
deliver a result marker ahead of its step's diagnostics and Summary.

| Recipe | Steps |
| --- | --- |
| gate | lock (`cargo metadata --locked`), openspec (`openspec validate --all --strict`), models (Quint typecheck and bounded simulation), models-results, no-docker, web-inputs, model-image-inputs, api-generated, api-fresh, checks (pins, fmt check, large files, output cases), clippy, compilation, tests, crap, coverage, doc; `web` runs in parallel |
| test | compilation, tests |
| clippy | clippy |
| image | build, tag |
| pins | image |

The runner image's web stage and the gate's `web` step both run `just web-test` with the pinned Node and `ui/pnpm-lock.yaml`. The recipe runs the UI tests and `pnpm build` (TypeScript and Vite). The gate starts `web` alongside the workspace checks and replays its log as one block so the report can attribute failures to the right step. No host Node or Docker socket is needed.

The output parser and recorded cases are ported from ruex origin/main `80a5fb0`.
Run `bash just/tests/ci-output-test.sh` without Docker to check the compact report.

`just models` queues the short Quint checks as a container job. The gate's `models`
step runs the same check inside the gate job without contacting the queue. Deep checks
run separately via `just models-deep` and never run in the gate. Regenerate the
recorded queue verdicts with `just models-results [model]`; the gate checks their
freshness offline. See [reading a results table](../models/README.md#reading-a-results-table).

The `openspec` step (`just/scripts/openspec-check.sh`) is mandatory: it fails when the `openspec` CLI is not found (the
job installs it from the lock; a local `just gate` needs it on `PATH`) and when it validated nothing. `openspec validate --all`
prints no error lines, so the script reads the JSON report and prints each invalid item's issues as
`error: <type>/<id> <path>: <message>`, which the report shows under the step. `bash just/tests/openspec-test.sh`
checks this against a deliberately broken fixture spec (`just/tests/ci-output-cases/openspec-broken`).

The emitter-owned Rust in `crates/wrq-api/src/generated/` is excluded from CRAP and the
per-function coverage floor because it is not hand-maintained. The `api-generated` step checks its generated headers.
The `api-fresh` step compares a clean compile with the submitted output; fix a mismatch with `just api` and commit it.

The `no-docker` step (`just/scripts/no-docker-check.sh`) fails, naming the file and line, when a test file outside
the `e2e` set (under a crate's `tests/`, or a `*_tests.rs`) names a Docker socket or `DOCKER_HOST`, or runs `docker`
(`Command::new("docker")`, `"docker",` in an argument list) and holds no `FakeDocker`. A file that names them only as
text, such as a unit file or a compose file a test parses, is listed in `just/lib/docker-text.txt` with its reason; the
fake's own crate is not read. `bash just/tests/no-docker-check-test.sh` checks the script and `gate.fail-no-docker` in
`just/tests/ci-output-cases` the report. The gate has no `leaks` steps any more: a test on the fake fails when it leaves an
object, and `just e2e` runs `ci-leaks.sh` after the tests that use a real Docker. A test that does remove its own
objects when it ends, fails or panics (the guards in `crates/wrq-runner/tests/support/scratch.rs`,
`docker_fixture_tests::Created` and `owned::remove_runner_objects`).

This workflow builds CI images and runs CI containers only. Deployment and
acceptance check 4 remain separate, manual work.

## Labels

Everything wrq creates on the Docker host carries the wrq labels (`mdbook/reference/glossary.md`, "wrq labels"), so it can be told from another tenant's:

| Label | Value |
| --- | --- |
| `wrq.managed` | `true` |
| `wrq.component` | `ci-image`, `model-check-image` (and legacy `tla-image`, `quint-image`), `runner-image` (the image builds); `ci-run` (the guard, containers, networks and images of a CI run, and what its tests create unless they say `test`); `job` (the resources of a container job, from the compose override and the persistent volumes); `test` (a test fixture); `runner` (the runner container and its volumes) |
| `wrq.created` | UTC time in Unix milliseconds (`$(date -u +%s)000` in a script) |
| `wrq.pin` | on a pinned image, its tag: the generic job image uses its content tag, the model-check and runner images their tag |

`wrq.ci.run`, `wrq.job`, `wrq.host`, `wrq.persistent`, `wrq.source.*`, `wrq.model-check.build` and the other labels stay as they were. A runner adds `wrq.runner=<instance id>` to every job resource it creates (an image build has `wrq.image.runner`), and its sweep removes only what carries its own id; the runner's own container and volumes carry `wrq.runner=<container name>` instead. Every script of `just/` and `docker/` that runs `docker build`, `create`, `run`, `volume create` or `network create` passes `--label wrq.managed=true`, except the two shared cache volumes (see above), which it creates by name and does not label; `crates/wrq-cli/tests/labels.rs` checks this without Docker. Images already on the host are not rebuilt for it: they carry the labels from their next build.

## What removes what

Nothing here removes an object by a name pattern, the host label alone or a missing label. Each place lists
its candidates, then checks the object's own inspected labels for its owner's, and an object with no wrq label
at all is never touched (`every_removal_in_a_script_checks_an_owner_label` in `crates/wrq-cli/tests/labels.rs`
keeps the scripts to this):

| Where | Removes | Owner label checked |
| --- | --- | --- |
| runner sweep and `maintain` (`retention.rs`) | its own orphaned containers, networks, volumes, images | `wrq.runner=<own id>` and `wrq.host` |
| a job's cleanup and stop (`lifecycle.rs`) | the job's containers, networks, volumes (not persistent), images it built; then what its own processes made, which carries the CI shim's `wrq.ci.run=<job id>` and the test runner's labels | `wrq.runner`, `wrq.host`, `wrq.job`; for the second kind `wrq.managed=true` and `wrq.ci.run=<job id>` (no persistent volume) |
| `just/scripts/ci-clean.sh`, the end of `just e2e` (`just/scripts/ci-leaks.sh`) | labelled containers, networks, volumes, images (`just e2e`: those its tests left) | `wrq.ci.run=<run>` |
| `just/scripts/dev.sh` (`just dev`, `just shots`) | its fixture server and browser containers and images | `wrq.dev.run=<run>` |
| `just runner-down` | the runner's container, when no unit manages it (its state and config volumes stay) | `wrq.runner=<container name>` |
| image builds (`just/scripts/runner.sh image`, `model-check-image.sh`) | their intermediate images | `wrq.runner.build`, `wrq.model-check.build` |
| Docker-backed test fixtures (`wrq-runner/tests/support/scratch.rs`, `wrq-cli/tests/support/owned.rs`, `wrq-coordinator/src/docker_fixture_tests.rs`) | the objects their own runner made on the test's unique host | `wrq.runner=<the test's runner id>` and `wrq.host`, plus `wrq.job` for a kill; a test's own build marker for its image |
| `just docker-clean` | old, unused containers, networks and volumes | `wrq.managed=true` and `wrq.created` |

An attempt started before `wrq.runner` existed leaves its objects to `just docker-clean`.

## Cleaning up

`just docker-clean [--dry-run] [--days N]` removes what wrq left on the Docker host of the `wrq` context (`wrq config show`, default `pve`; `WRQ_CI_DOCKER_CONTEXT` is a deprecated alias): the containers, networks and volumes with `wrq.managed=true` that nothing uses and whose `wrq.created` is older than N days (default 2). It needs `jq` on the machine that runs it. `--dry-run` prints what it would remove and removes nothing; run that first on a new host.

- It lists with the exact label `wrq.managed=true`, then reads each object's own labels: a label listing is only a list of candidates (filters of different labels combine as AND on pve's Podman, measured on, but a listing must not be trusted to be exact), so the labels of each object are checked. An object without `wrq.managed=true` or without a `wrq.created` time is never touched, so neither are the shared `cargo-registry` and `sccache` volumes.
- It keeps a running container, every volume and network a remaining container uses, and the runner's state. It lists old managed images but never deletes them: use `wrq images clean-job-images` to preview the runner's cleanup, which knows the host config.
- A container goes first, so the volume or network only it used can go in the same run. What Docker refuses to remove is reported and the exit status is 1.
- It prints one line per object and the space freed. Sizes come from Docker: an image's size counts layers other images share, a container's is its writable layer, a volume's comes from `docker system df -v` (0 when unlisted), so the total is an estimate.

`crates/wrq-cli/tests/docker_clean.rs` checks all this against a fake Docker client that lists every object whatever the filter; it needs no Docker.
