ARG RUST_IMAGE
ARG DOCKER_IMAGE
ARG RUNTIME_IMAGE
FROM ${DOCKER_IMAGE} AS docker
FROM mirror.gcr.io/library/node:22.23.5-bookworm-slim@sha256:e9f565d32859f0cbfb52125eafe8be39390f24dac302dc3cdf566e8ba3ab21ee AS web
# Pinned just 1.59.0 musl binary for both amd64 and arm64.
RUN arch="$(uname -m)" \
 && case "$arch" in \
      x86_64)  just_arch=x86_64;  just_sha=409044617b6f06517c1035e55ca38c8c856ff8b650e41bc2aa1ef82d5903a23e ;; \
      aarch64) just_arch=aarch64; just_sha=23871b1702bfd550fb5f901778fd4290ecf2ee034a45a889fbe96d89b188086d ;; \
      *) echo "unsupported arch: $arch" >&2; exit 1 ;; \
    esac \
 && apt-get update -qq && apt-get install -y --no-install-recommends curl ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && curl -fsSL "https://github.com/casey/just/releases/download/1.59.0/just-1.59.0-${just_arch}-unknown-linux-musl.tar.gz" -o /tmp/just.tar.gz \
 && echo "${just_sha}  /tmp/just.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/just.tar.gz -C /usr/local/bin just \
 && rm /tmp/just.tar.gz
WORKDIR /src
COPY just/web.justfile justfile
COPY just/deps/node.version just/deps/node.version
COPY ui/package.json ui/package.json
COPY ui/pnpm-lock.yaml ui/pnpm-lock.yaml
RUN cd ui && npx --yes "$(node -p 'require("./package.json").packageManager')" install --frozen-lockfile --network-concurrency 4 --fetch-retries 5
COPY ui/ ui/
COPY mdbook/development/ui-requirements.md mdbook/development/ui-requirements.md
ARG BUILD_ID
LABEL wrq.runner.build=${BUILD_ID}
RUN just web-test

ARG RUST_IMAGE
FROM ${RUST_IMAGE} AS build
RUN test "$(rustc --version | cut -d ' ' -f 2)" = "1.99.1"
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/wrq-api/Cargo.toml crates/wrq-api/Cargo.toml
COPY crates/wrq-cli/Cargo.toml crates/wrq-cli/Cargo.toml
COPY crates/wrq-manager/Cargo.toml crates/wrq-manager/Cargo.toml
COPY crates/wrq-core/Cargo.toml crates/wrq-core/Cargo.toml
COPY crates/wrq-runner/Cargo.toml crates/wrq-runner/Cargo.toml
RUN for d in crates/wrq-api crates/wrq-manager crates/wrq-core crates/wrq-runner; do \
      mkdir -p "$d/src" && printf '//! stub\n' > "$d/src/lib.rs"; \
    done \
 && mkdir -p crates/wrq-cli/src/bin \
 && printf '//! stub\n' > crates/wrq-cli/src/lib.rs \
 && printf '//! stub\nfn main() {}\n' > crates/wrq-cli/src/main.rs \
 && printf '//! stub\nfn main() {}\n' > crates/wrq-cli/src/bin/wrqd.rs \
 && cargo build --release -p wrq-cli --locked \
 && rm -rf crates/*/src target/release/wrq target/release/wrqd target/release/deps/wrq_* target/release/deps/libwrq_* target/release/.fingerprint/wrq-*
COPY .wrq.toml ./
COPY docker.compose/ docker.compose/
COPY docker/job-image/ docker/job-image/
COPY just/deps/ just/deps/
COPY just/scripts/ just/scripts/
COPY crates/ crates/
ARG BUILD_ID
LABEL wrq.runner.build=${BUILD_ID}
ARG WRQ_BUILD_COMMIT
RUN printf '%s\n' "$WRQ_BUILD_COMMIT" | grep -Eq '^[0-9a-f]{40}$' \
 && WRQ_BUILD_EPOCH="$(date +%s)" WRQ_BUILD_VERSION_SUFFIX="-$(printf '%.7s' "$WRQ_BUILD_COMMIT")" cargo build --release -p wrq-cli --locked

ARG RUNTIME_IMAGE
FROM ${RUNTIME_IMAGE} AS runtime
RUN apt-get update -qq && apt-get install -y --no-install-recommends git jq ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY --from=docker /usr/local/bin/docker /usr/local/bin/docker-real
COPY --from=docker /usr/local/libexec/docker/cli-plugins/docker-compose /usr/local/libexec/docker/cli-plugins/docker-compose
RUN ln -s /usr/local/bin/docker-real /usr/local/bin/docker \
 && docker-real --version | grep -F '28.5.2' \
 && docker-real compose version | grep -F '2.40.3'
# The runner identifies its own source rather than that of a build stage.
# `just runner-image` adds the revision, version, creation time and host.
LABEL org.opencontainers.image.title="wrq runner" \
      org.opencontainers.image.source="https://github.com/martynovs/wrq"
COPY --from=build /src/target/release/wrq /usr/local/bin/wrq
COPY --from=build /src/target/release/wrqd /usr/local/bin/wrqd
COPY --from=web /src/ui/dist /usr/local/share/wrq/ui
COPY examples/mgr-host/wrq-serve.container \
     examples/mgr-host/wrq-manager.container \
     examples/job-host/wrq-runner.container \
     examples/job-host/wrq-watchdog.container \
     /usr/local/share/wrq/quadlets/
COPY examples/mgr-host/host.toml /usr/local/share/wrq/quadlets/mgr-host.toml
COPY examples/job-host/host.toml /usr/local/share/wrq/quadlets/job-host.toml
COPY just/scripts/runner-version-manifest.sh /usr/local/share/wrq/
RUN . /usr/local/share/wrq/runner-version-manifest.sh \
 && version=$(wrqd version --long | awk '{print $2}') \
 && write_manifest wrqd "$version" > /usr/local/share/wrq/manifest.toml
ARG WRQ_BUILD_COMMIT
LABEL wrq.runner.executable.commit=${WRQ_BUILD_COMMIT}
ENV DOCKER_BUILDKIT=0 COMPOSE_BAKE=false MALLOC_ARENA_MAX=2
ENTRYPOINT ["wrqd"]
