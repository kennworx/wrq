# Tools volume isolation

Projects can share the host's read-write `wrq-tools` volume at `/opt/wrq/tools`
without sharing their installed Rust toolchains. Give each project its own
`WRQ_TOOLS_PROJECT` value, such as `wrq` or `my-project`.

#### `jobs.tools-selector`

Names must match `[a-z0-9][a-z0-9_-]{0,63}`. Unset selects `default`.
An explicitly empty selector is refused, as is any other invalid name.

This is a
convention for trusted jobs, not a security boundary. Two jobs that select the same
name share its state.

## Image and job entries

The image provides `wrq-tools-exec COMMAND [ARG...]`. It validates the selector and
paths, asks `wrq-tools-install --check-env` to check mise `[env]`, and then execs the
command. It exports the following paths, with `<project>` replaced by the selector:

| Variable | Path |
| --- | --- |
| `MISE_DATA_DIR` | `/opt/wrq/tools/projects/<project>/mise/data` |
| `MISE_CACHE_DIR` | `/opt/wrq/tools/projects/<project>/mise/cache` |
| `MISE_STATE_DIR` | `/opt/wrq/tools/projects/<project>/mise/state` |
| `RUSTUP_HOME` | `/opt/wrq/tools/projects/<project>/rustup` |
| `CARGO_HOME` | `/opt/wrq/tools/projects/<project>/cargo` |
| `MISE_CARGO_HOME` | `/opt/wrq/tools/projects/<project>/cargo` |
| `MISE_RUSTUP_HOME` | `/opt/wrq/tools/projects/<project>/rustup` |
| `WRQ_TOOLS_COMPLETE_DIR` | `/opt/wrq/tools/projects/<project>/.wrq-complete` |

The wrapper prepends the selected cargo's `bin` to `PATH` unless it is already first.
The installer validates the selection again. Rust entries point to that namespace's
cargo proxies; Rust staging stays in the namespace's mise data.

#### `jobs.tools-paths`

The wrapper and installer refuse conflicting environment variables, mise `[env]` settings and paths that link to another project’s toolchain.
Browser, Quint, npm and bun download paths stay shared.

### Concurrent installs

The [shared tools volume](../using/container-jobs.md#shared-tools-volume) uses
`/opt/wrq/tools/projects/<project>/.install.lock` for each namespace. Configure
the lock wait with `WRQ_TOOLS_LOCK_TIMEOUT_SECS` and the install timeout with
`WRQ_TOOLS_INSTALL_TIMEOUT_SECS`. A stalled install in another namespace does
not hold this lock.

Run the wrapper in **each independent tool-using shell**. For example, run the first
line in one workflow step and the second in another, each from the directory containing
`mise.toml` and `mise.lock`:

```bash
WRQ_TOOLS_PROJECT=wrq wrq-tools-exec bash -ec 'wrq-tools-install; mise exec -- cargo --version'
WRQ_TOOLS_PROJECT=wrq wrq-tools-exec bash -ec 'wrq-tools-install; mise exec -- rustc --version'
```

The wrapper does not activate mise. Do not depend on the image's `ENTRYPOINT` when
an entry overrides it, or on an installer child setting its parent's environment.
wrq's recipe and runner-version build entries select `wrq` and run the installer and
the recipe inside the wrapper. Their Compose files mount the existing `cargo-registry`
volume at `/opt/wrq/tools/projects/wrq/cargo/registry`; sccache is unchanged.

### Adapting another project

Set `WRQ_TOOLS_PROJECT` consistently in the project's container jobs and CI
steps. Run `wrq-tools-install` inside the wrapper from the directory containing
`mise.toml` and `mise.lock`. Preserve the wrapper's `MISE_*`, `RUSTUP_HOME`,
`CARGO_HOME` and `PATH` in child processes. Do not override them in mise `[env]`.

If you mount a separate Cargo registry cache, use the selected Cargo home.
For example, `WRQ_TOOLS_PROJECT=my-project` puts the registry at
`/opt/wrq/tools/projects/my-project/cargo/registry`. A separate sccache mount
does not need to move.

## Rollout and cutover

1. [Build and test the candidate image](../development/generic-image.md#testing-a-candidate-image)
   before changing the host's `current` alias. Keep the previous image tag and matching
   job entries and registry mounts for rollback.
2. Update the image, wrapper calls and registry mounts together. Check the
   selected namespace in each independent CI step and container entry.
   `just/tests/tools-namespace-test.sh` exercises overlapping readers and
   different component sets for the same Rust version using simulated tools.
   It does not check the configuration of a running CI service.
3. Allow space for a cold install in each new namespace. The installer does
   not import, move or remove existing Rust or mise data. Jobs already using
   legacy paths continue to share that state until they exit. Namespaces
   separate projects, not conflicting requirements within the same project.
4. Keep legacy data until all jobs that use it have finished and cannot
   restart. A published stage may still have readers even after its public
   link changes. Never remove the entire volume to retire one namespace.

### Roll back across this cutover

Moving the image alias back is not enough. A legacy image lacks `wrq-tools-exec`,
and its registry mount must match the legacy Cargo home. Restore the matching
image, entries and mounts for every affected job and CI step before starting
jobs on that image. Leave both trees in place while either has users.

### Disk use

#### `jobs.tools-cap`

Each cold namespace adds its own installed tool and Rust trees. Retained legacy
files and shared downloads also count toward `[tools] max_size` (default 40 GiB).
This is a whole-volume pre-install check, not a per-project quota or a hard limit:
a cold install or reinstall is refused when the measured volume is already over
that cap; warm runs are not measured. Allow space for cold installs before cutover.
