# Tools volume isolation

wrq and ruex can share the host's read-write `wrq-tools` volume at `/opt/wrq/tools`
without sharing their installed Rust toolchains. Selection is explicit: set
`WRQ_TOOLS_PROJECT=wrq` or `WRQ_TOOLS_PROJECT=ruex`. Names must match
`[a-z0-9][a-z0-9_-]{0,63}`. Unset selects `default`, a shared compatibility namespace.
An explicitly empty selector is refused, as is any other invalid name. This is a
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
cargo proxies; Rust staging stays in the namespace's mise data. Conflicting variables,
mise `[env]` settings and paths that link out of the namespace are not supported.
Browser, Quint, npm and bun download paths stay shared; each namespace serialises its own installs and verification under `/opt/wrq/tools/projects/<project>/.install.lock` with bounded lock-wait (`WRQ_TOOLS_LOCK_TIMEOUT_SECS`) and install (`WRQ_TOOLS_INSTALL_TIMEOUT_SECS`) timeouts.

Run the wrapper in **each independent tool-using shell**. For example, run the first
line in one Forgejo step and the second in another, each from the directory containing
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

### Required ruex interface

- In every ruex container-job and Forgejo entry that invokes `wrq-tools-install`,
  `mise`, cargo or Rust, set `WRQ_TOOLS_PROJECT=ruex` and wrap the complete tool-using
  command in `wrq-tools-exec` in each independent shell.
- Inside that command, invoke `wrq-tools-install` from the directory containing
  `mise.toml` and `mise.lock`, before using tools.
- Preserve the wrapper's `MISE_*`, `RUSTUP_HOME`, `CARGO_HOME` and `PATH` for all
  descendants. Do not override them in mise `[env]`.
- Mount the existing `cargo-registry` at `/opt/wrq/tools/projects/ruex/cargo/registry`
  wherever used, and keep sccache as before. Ship both entry routes together for the
  owner to validate against the new image.

## Rollout and cutover

1. The owner [builds the candidate image first](pve-operator.md#roll-out-the-generic-job-image),
   without moving `wrq-job:current`. Verify the candidate per the operator guide.
2. Have the wrq and ruex entries and registry mounts ready before moving the alias.
   Verify that both projects select their own namespace on the entry routes they use,
   including independent Forgejo tool steps. Do not claim isolation until both projects
   use the new image and entries. The disposable gate fixture
   (`just/tests/tools-namespace-test.sh`) checks the same Rust version with different
   component sets and overlapping readers using fake tools; it does not validate a
   live Forgejo or ruex deployment.
3. Old images keep using the old root paths and absolute links until their jobs
   end. They remain exposed to the original collision. New namespaces cold-install
   alongside them; they do not move, delete or import the old Rust or mise state.
   Another project's namespace does not address same-project component conflicts;
   those are covered separately by.
4. Only after every legacy user has ended and no further legacy jobs can start may
   the owner remove legacy data, using a separately reviewed safe procedure. There
   is no automatic deletion of a mounted volume or of a namespace a job is using.
   Do not delete a published stage just because its namespace is old.

### Roll back across this cutover

Before promotion, keep the previous image content tag and its compatible entry and
registry mount configuration for both wrq and ruex, covering their container-job and
Forgejo routes. An alias-only rollback is not sufficient: the legacy image lacks
`wrq-tools-exec`, and its registry mount must match the legacy Cargo home. If rollback
is needed, coordinate the switch back to the matching image, entries and mounts before
starting jobs on the legacy image. Leave both trees in place while either has users.

### Disk use

Each cold namespace adds its own installed tool and Rust trees. Retained legacy
files and shared downloads also count toward `[tools] max_size` (default 40 GiB).
This is a whole-volume pre-install check, not a per-project quota or a hard limit:
a cold install or reinstall is refused when the measured volume is already over
that cap; warm runs are not measured. Allow space for cold installs before cutover.
