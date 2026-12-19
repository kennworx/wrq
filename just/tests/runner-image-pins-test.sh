#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
if grep -nE 'wrq-ci|CI_IMAGE' docker/runner.Dockerfile just/scripts/runner.sh; then
    echo 'runner image must not depend on the legacy CI image' >&2
    exit 1
fi
rust=$(cat just/deps/runner-rust-image)
case "$rust" in mirror.gcr.io/library/rust:*@sha256:*) ;; *) echo 'runner Rust image must be pinned to mirror.gcr.io' >&2; exit 1;; esac
grep -Fq -- '--build-arg "RUST_IMAGE=' just/scripts/runner.sh
grep -Fq 'FROM ${RUST_IMAGE} AS build' docker/runner.Dockerfile
runtime=$(cat just/deps/runner-runtime-image)
case "$runtime" in mirror.gcr.io/library/debian:*@sha256:*) ;; *) echo 'runner runtime image must be pinned to mirror.gcr.io' >&2; exit 1;; esac
grep -Fq -- '--build-arg "RUNTIME_IMAGE=' just/scripts/runner.sh
grep -Fq 'FROM ${RUNTIME_IMAGE} AS runtime' docker/runner.Dockerfile
docker_image=$(cat just/deps/runner-docker-image)
case "$docker_image" in mirror.gcr.io/library/docker:*@sha256:*) ;; *) echo 'runner Docker CLI image must be pinned to mirror.gcr.io' >&2; exit 1;; esac
grep -Fq -- '--build-arg "DOCKER_IMAGE=' just/scripts/runner.sh
grep -Fq 'FROM ${DOCKER_IMAGE} AS docker' docker/runner.Dockerfile
grep -Fq 'COPY --from=docker /usr/local/bin/docker /usr/local/bin/docker-real' docker/runner.Dockerfile
grep -Fq 'docker-real compose version' docker/runner.Dockerfile
version=$(awk -F '"' '/^channel =/ {print $2}' rust-toolchain.toml)
grep -Fq "test \"\$(rustc --version | cut -d ' ' -f 2)\" = \"$version\"" docker/runner.Dockerfile
