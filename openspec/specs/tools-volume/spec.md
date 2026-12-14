# tools-volume Specification

## Purpose

Keep each project's installed tools and Rust components usable while trusted projects share one tools volume.

## Requirements

### Requirement: Explicit project tools namespace

The generic job image SHALL provide `wrq-tools-exec COMMAND [ARG...]`. It SHALL reject selectors other than `[a-z0-9][a-z0-9_-]{0,63}` and use `default` only when `WRQ_TOOLS_PROJECT` is unset. It SHALL export `MISE_DATA_DIR`, `MISE_CACHE_DIR`, `MISE_STATE_DIR`, `RUSTUP_HOME`, `CARGO_HOME`, `MISE_CARGO_HOME`, `MISE_RUSTUP_HOME` and `WRQ_TOOLS_COMPLETE_DIR` under `/opt/wrq/tools/projects/<project>`, prepend that cargo's `bin` to `PATH`, then exec the command. The installer SHALL validate the same selection and use those paths, not the legacy paths. Both SHALL refuse conflicting environment and mise `[env]` settings. The image and Compose override SHALL NOT supply fixed project tool paths.

#### Scenario: Independent commands in one project

- **WHEN** two independent job steps use `wrq-tools-exec` with the same valid selector
- **THEN** both commands receive the same tools paths, regardless of container entrypoint

#### Scenario: wrq uses the shared cargo registry

- **WHEN** a wrq recipe or runner-version build uses the tools volume
- **THEN** its entry selects `wrq` and wraps installation and tool use, and Compose mounts `cargo-registry` at `/opt/wrq/tools/projects/wrq/cargo/registry`

#### Scenario: Same Rust version with differing component sets

- **WHEN** jobs in different namespaces use the same Rust version with different locked components
- **THEN** their mise entries, proxies, toolchains and completion records are separate, and a cold install in one does not change an active reader in the other

### Requirement: Legacy and namespaced tools coexist

Namespaced installers SHALL leave legacy mise state, Rust homes and completion records in place and SHALL NOT reuse them. The existing download paths, single install lock and whole-volume cold-install cap SHALL remain shared. Only old, incomplete and unreferenced Rust stages in the selected namespace may be retired under the existing stage lock and age checks.

#### Scenario: A legacy image is still using the volume

- **WHEN** a new namespace cold-installs while an old image uses the legacy layout
- **THEN** the legacy tree and its symlinks remain usable and count toward the cap alongside every namespace
