## ADDED Requirements

### Requirement: Old unused wrq objects can be removed
`just docker-clean [--dry-run] [--days N]` SHALL remove the containers, networks and volumes on the
Docker host of `WRQ_CI_DOCKER_CONTEXT` that carry `wrq.managed=true`, are older than N days (default 2,
by `wrq.created`) and are used by nothing. It SHALL verify each listed object's own labels and SHALL NOT
remove an object without `wrq.managed=true` or without a `wrq.created` time, a running container, an object
a remaining container uses, any image, or the runner's state (`wrq.component=runner`,
`wrq.persistent=true`). It SHALL print each object and the space freed, and with `--dry-run` SHALL remove
nothing.

#### Scenario: Objects of other tenants
- **WHEN** the listing returns objects without `wrq.managed=true`
- **THEN** none is removed

#### Scenario: Pinned and used objects
- **WHEN** an old labelled image is named by a pin file, or an old labelled volume, network or image is used by a container that stays
- **THEN** it is kept

#### Scenario: Dry run
- **WHEN** `--dry-run` is given
- **THEN** the objects that would go are printed and nothing is removed

#### Scenario: Standalone cleanup leaves image removal to the runner
- **WHEN** a managed image is older than the limit, has no users and is not named by a checkout pin
- **THEN** the script reports it as kept without deleting it or untagging it

#### Scenario: Old unused objects
- **WHEN** a labelled container, network or volume is older than the limit and nothing uses it
- **THEN** it is removed and printed, and the space freed is reported
