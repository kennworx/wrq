## MODIFIED Requirements

### Requirement: Isolated CI resources and bounded concurrency

Each run SHALL have a unique labelled Compose project and shared external cargo
registry and sccache volumes: the Docker host's own `cargo-registry` and `sccache`,
created by name when missing and never relabelled, resized or removed by a run. A run
SHALL keep no other volume past its cleanup; cargo's target directory SHALL be the
container's own layer.

#### Scenario: interrupted test run
- **WHEN** the CI invocation is interrupted while tests have sibling containers
- **THEN** its siblings are removed by label, caches survive and other runs remain

#### Scenario: a finished run
- **WHEN** a run ends, with the two shared volumes missing or present
- **THEN** the only volumes on the daemon are `cargo-registry` and `sccache`, and an existing one is not changed

An interim `WRQ_CI_SLOTS` limit SHALL prevent unbounded concurrent runs. Tests and gate
SHALL mount the rootless Podman socket, label every test resource with the run,
and clean only that run's containers, networks, images and temporary volumes
on completion or interruption. Clippy SHALL receive no socket. Concurrent runs,
including two from one checkout, SHALL share no target output. Test images SHALL use a reachable mirror
with prerequisite failures documented.

#### Scenario: uncatchable client loss
- **WHEN** a clippy or test client dies during launch, execution or cleanup
- **THEN** an owner started before the recipe's resources cleans them independently,
  the clippy job has no socket, and its slot is held until remote resources are gone
