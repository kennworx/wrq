# Generic job image: tools probes

## Using the shared tools volume

A container job opts in with `tools = true`. wrq mounts the host's read-write
`wrq-tools` volume at `/opt/wrq/tools`. A CI runner can receive the same mount
through its job configuration. See [tools volume isolation](../operating/tools-volume-isolation.md)
for project paths, entry commands and rollout.

The published image is `ghcr.io/martynovs/wrq-job:current`. This repository's
`clippy`, `test` and `gate` jobs use the version promoted on the host.
Their entry runs `wrq-tools-install` before the recipe, so Rust,
nextest, coverage tools and other project tools come from `mise.lock`. `just ci`
submits those jobs to wrq. `WRQ_CI_VIA=script` is not supported for these jobs.

The installer checks existing tools and installs missing ones under a lock in
`/opt/wrq/tools/projects/<project>/.install.lock`. It also takes the lock on a
warm run. Lock waits and installs have separate timeouts. The host's `[tools]`
`max_size` sets `WRQ_TOOLS_MAX_BYTES` (default 40 GiB). A cold install or
reinstall fails if the whole volume already exceeds the cap. A warm run skips
the size check.

## What the installer verifies

#### `jobs.tools-verification`

The installer checks known downloads before writing completion records. If an
existing tool fails verification, the installer reports the failing probe
instead of deleting an installation that another job may be using.

| Locked tool | Check |
| --- | --- |
| Rust toolchains | Component versions and target compilation. The `nightly-2026-11-23` pin also requires rustfmt. |
| GitHub releases of cargo-nextest, cargo-llvm-cov, cargo-crap, sccache and just | Nonempty executable in the locked install directory. |
| Node, OpenSpec and TypeSpec packages | Node and npm executables, package names and versions, and the OpenSpec and TypeSpec compiler executable links. |
| `npm:playwright-core` and `npm:@informalsystems/quint` | The corresponding Chromium and Rust evaluator downloads, not just the npm packages. |

After a cold install the installer warns once for each locked tool outside the
allowlist. Its completion records do not cover those tools' postinstall downloads.

## Testing a candidate image

`just ci image --build-only` builds the content tag on the configured Docker
host without moving the `current` or `selected` aliases. It refuses to
overwrite an existing content tag. To check the Rust tools, build
`just/tests/rust-tools-smoke/Dockerfile` with the repository root as the build
context and `TOOLS_SMOKE_IMAGE` set to the candidate image reference. Its
entry checks rustc, Cargo, Clippy, rustfmt, llvm-cov and llvm-profdata.

The gate also runs `just/tests/tools-namespace-mise-test.sh` with pinned mise
and a disposable tools tree. It checks that a project cannot accidentally
redirect the selected Cargo or Rust homes through mise configuration or `PATH`.

### Timing and concurrency

`just/tests/tools-image-acceptance-test.sh` uses the **default Docker context**,
not the wrq build context. Run it only if that daemon is disposable, has the
image and can mount this checkout. This example tests the published image.
To test a candidate, set `IMAGE` to its exact image reference instead.

```sh
IMAGE=ghcr.io/martynovs/wrq-job:current sh just/tests/tools-image-acceptance-test.sh
```

Each round uses one fresh named volume for a standalone cold install, then
another for two simultaneous cold jobs and a warm job. The script initializes
the second volume mount before starting the pair to avoid a race in Docker's
volume population. It installs nothing during that step.

These measurements used the generic job image at content tag `2026.4.0-4068b65c9fab`, Node 22.14.0 and a
postinstall that downloads `https://example.com`. Times in milliseconds include
lock waiting but exclude container startup.

| Round | Cold | Concurrent first | Concurrent second | Warm |
| --- | ---: | ---: | ---: | ---: |
| 1 | 35,679 | 33,866 | 33,868 | 139 |
| 2 | 41,768 | 37,075 | 37,062 | 138 |
| 3 | 29,267 | 32,696 | 32,693 | 140 |

Both jobs in each pair exited 0. One logged an installation, the other a lock
wait. The warm job logged no installation. These times depend on the small
lockfile and network, not just the image.

### Checking the runner mount

To check the deployed image through wrq, use a disposable host with room for
two concurrent jobs. Start the following command from the repository root in
two terminals against a fresh tools volume. **Do not empty a shared volume to
force a cold run.**

```sh
wrq run -f just/tests/tools-smoke/job.toml tools-smoke
```

Inspect both job containers on that host while they run. Check the volume name,
mount path and tools environment. Both jobs should pass, one installing and the
other waiting for the lock. Repeat once on the same volume and check that the
warm job installs nothing.

To check file locking independently of downloads, submit the two-service fixture:

```sh
wrq run -f just/tests/tools-flock-job.toml tools-flock
```

The holder locks a file on a shared named volume. The job checks that a
nonblocking lock attempt fails, signals the holder to release it, then acquires
the same lock. A successful job verifies exclusion across the two containers.

## Incomplete installs and postinstall downloads

The following probes describe mise 2026.4.0 with Node 22.14.0. They are not a
guarantee for other backends. The original `just/tests/tools-install-test.sh`
fixtures use the legacy volume layout. Do not use the legacy image test as a
check of a namespaced image.

Killing `mise install --locked` during installation left the marker
`$MISE_CACHE_DIR/node/22.14.0/incomplete`. `mise install --locked --dry-run-code`
returned nonzero for both a missing tool and this incomplete install. A locked
retry replaced a partial directory, removed the marker and made the query
return zero. Clearing mise's cache before recovery would also remove the marker.

Killing mise **during a postinstall hook** instead left no incomplete marker.
The locked query still reported the tool installed, even though the simulated
download had not finished. This is why the installer checks known downloads
separately rather than relying on mise's warm query alone.

### Download identities

On Linux, `@informalsystems/quint` 0.34.0 downloaded its Rust evaluator into
an empty `QUINT_HOME`. The only file left was the executable
`rust-evaluator-v0.8.0/quint_evaluator` (2,200,712 bytes). The package's
`binaryManager.js` specified `v0.8.0`. There was no separate version or hash
marker. The path and size describe one release and do not prove integrity.

In `playwright-core` 1.56.1, `browsers.json` maps Chromium to revision `1194`.
The registry code selects `chromium-1194` and writes an empty
`INSTALLATION_COMPLETE` after extraction. This observation comes from the
package source. `sh just/tests/tools-install-test.sh download-shapes` checks
simulated files in both layouts, including a missing marker, without downloading
Chromium or testing installer recovery.

## CI runner options

On an isolated Docker host, `sh just/tests/tools-install-test.sh runner-options`
runs the probe's pinned runner image with `exec --container-opts`. The
probe mounts the Docker socket into the runner. Use it only with trusted fixtures
on a disposable daemon.

The service checks `PROBE_VALUE=yes` and writes a file to a fresh volume at
`/probe`. The job checks both the variable and the file. `runner-options-ok`
confirms that `exec` passed the options to both containers. This does not test
the one-job `container.options` route or its `valid_volumes` policy. Check the
actual task and service mounts separately when validating a CI deployment.
