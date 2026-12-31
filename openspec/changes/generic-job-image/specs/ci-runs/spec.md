## MODIFIED Requirements

### Requirement: Remote recipes use the same local recipe

`just ci gate`, `just ci test <filterset>` and `just ci clippy` SHALL execute the
root recipe in a source image on `WRQ_CI_DOCKER_CONTEXT` (default `default`). CPU and
memory caps SHALL default to 4 and 8g. The source image SHALL be built `FROM` the generic job image, which holds no
project tool, is `linux/amd64` only and has a tag computed from its Dockerfile, its install script and its mise
pins: `just ci image` SHALL build it on that host with the content tag in `just/deps/job-image` and move
`wrq-job:current` to it. Content tags MAY be used explicitly only for candidate verification, promotion and
rollback. Workflows, the default `.wrq.toml` and `job_image` SHALL name or default to
`wrq-job:current`. `just ci pins` SHALL fail, naming both values, on a stale content pin or a different image
name, and SHALL compare the host alias to the pinned image when Docker is reachable and the image exists. It
SHALL also fail when `mise.toml`'s `rust` differs from `rust-toolchain.toml`'s channel.
Only Docker, just and the Mac's standard shell tools SHALL be needed locally.

#### Scenario: A candidate job image is built for rollout

- **WHEN** the operator runs `just ci image --build-only`
- **THEN** it builds and labels the pinned content image without moving `wrq-job:current`
- **AND** the operator promotes it only after real Rust component verification against both gate checkouts' locks and both gates pass with the candidate tag
- **AND** a temporary wrq gate job file MAY set `CI_BASE_IMAGE` to the pinned candidate without changing the default image

#### Scenario: filtered tests
- **WHEN** an agent runs `just ci test 'test(docker_acceptance_)'`
- **THEN** the same nextest recipe selects that filter inside the CI container

#### Scenario: A workflow names another tag

- **WHEN** a workflow's `container.image` differs from `wrq-job:current`
- **THEN** `just ci pins` fails and prints both names

#### Scenario: The Dockerfile changes

- **WHEN** the Dockerfile changes by one byte
- **THEN** the computed tag differs, and `pins` fails until the pin is updated

#### Scenario: Another Rust version

- **WHEN** `mise.toml` pins a Rust version other than `rust-toolchain.toml`'s channel
- **THEN** `just ci pins` fails and prints both
