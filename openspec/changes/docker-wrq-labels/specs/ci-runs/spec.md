## ADDED Requirements

### Requirement: What wrq creates carries the wrq labels
Every image, volume, network and container that the scripts of `just/` and `docker/` create SHALL carry
`wrq.managed=true`, a `wrq.component` and `wrq.created` (Unix milliseconds, UTC); a pinned image SHALL also
carry `wrq.pin`, its tag. The shared `cargo-registry` and `sccache` volumes, created by name when missing,
SHALL carry none of them, and no other tenant's object SHALL be labelled or touched. The labels already in
use (`wrq.ci.run`, `wrq.job`, `wrq.host`, `wrq.persistent`, `wrq.source.*`, `wrq.tla.build`) SHALL stay.

#### Scenario: A script creates something
- **WHEN** a script of `just/` or `docker/` runs `docker build`, `create`, `run`, `volume create` or `network create`
- **THEN** the call passes `wrq.managed=true`, unless it creates one of the two shared cache volumes

#### Scenario: A pinned image is built
- **WHEN** the CI, TLA, Quint or runner image is built
- **THEN** it carries `wrq.component`, `wrq.created` and `wrq.pin` with its tag
