## ADDED Requirements

### Requirement: The CI recipes are jobs of the root job file
The root `.wrq.toml` SHALL declare container jobs `clippy`, `test` and `gate` that run the same recipes
as `just ci` in the compose project of `docker.compose/ci.yml`, with 4 CPUs, 8 GiB, a timeout (shorter
for `clippy` and `test` than the hour of `gate`) and the persistent volumes of `just ci`. A job SHALL end
with the exit code `just ci` gives and keep the `[step ...]` markers in its log.

#### Scenario: the job file is read
- **WHEN** the root `.wrq.toml` is parsed
- **THEN** each of the three jobs names `docker.compose/ci.yml`, declares 4 CPUs and 8 GiB, and its image tag is `just/deps/ci-image-tag` with the platform

#### Scenario: a passing and a failing crate
- **WHEN** `wrq run clippy` and `just/scripts/ci-run.sh clippy` run on a fixture crate that passes clippy, and on one that fails it
- **THEN** both give exit code 0 on the first and the same non-zero code on the second
