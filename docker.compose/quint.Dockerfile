ARG TLA_IMAGE
FROM mirror.gcr.io/library/node:22-bookworm-slim@sha256:e9f565d32859f0cbfb52125eafe8be39390f24dac302dc3cdf566e8ba3ab21ee AS quint
RUN apt-get update && apt-get install -y --no-install-recommends git curl ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY just/deps/quint.rev just/deps/apalache.version just/deps/apalache.sha256 docker.compose/quint-emit-dir.patch /pins/
RUN git init --quiet /src \
 && git -C /src remote add origin https://github.com/informalsystems/quint.git \
 && for attempt in 1 2 3 4 5; do git -C /src fetch --quiet --depth 1 origin "$(cat /pins/quint.rev)" && break; [ "$attempt" -lt 5 ] || exit 1; sleep 5; done \
 && git -C /src checkout --quiet FETCH_HEAD \
 && git -C /src apply /pins/quint-emit-dir.patch
WORKDIR /src/quint
RUN npm ci
WORKDIR /download
RUN for attempt in $(seq 1 30); do \
      curl --fail --location --silent --show-error --http1.1 -C - "https://github.com/apalache-mc/apalache/releases/download/v$(cat /pins/apalache.version)/apalache.tgz" -o apalache.tgz && break; \
      [ "$attempt" -lt 30 ] || exit 1; sleep 3; \
    done \
 && sha256sum -c /pins/apalache.sha256 \
 && mkdir -p /dist && tar -xzf apalache.tgz -C /dist

FROM mirror.gcr.io/library/rust:1.99@sha256:044749a776b68020753ae10781cf17230ca569ef6784cf0d19add9d14f60b6c8 AS wrq
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY just/deps/tlx.rev just/deps/tlx.repo just/deps/quint.rev just/deps/apalache.version just/deps/job-image just/deps/
COPY crates crates
COPY docker.compose docker.compose
COPY docker/job-image docker/job-image
COPY just/scripts just/scripts
COPY .wrq.toml ./
ENV CARGO_BUILD_JOBS=4
RUN --mount=type=cache,id=wrq-tla-registry-v2,target=/usr/local/cargo/registry \
    --mount=type=cache,id=wrq-tla-wrq-target,target=/src/target \
    cargo build --release --locked --bin wrq && cp target/release/wrq /usr/local/bin/wrq

FROM ${TLA_IMAGE}
COPY --from=quint /usr/local/bin/node /usr/local/bin/node
COPY --from=quint /src/quint /opt/quint
COPY --from=quint /dist/apalache /opt/wrq/quint-home/apalache-dist-0.62.4/apalache
COPY --from=wrq /usr/local/bin/wrq /usr/local/bin/wrq
COPY just/deps/quint.rev just/deps/apalache.version /opt/wrq/
COPY just/scripts/quint-dist-check.sh /opt/wrq/quint-dist-check.sh
RUN ln -s /opt/quint/dist/src/cli.js /opt/wrq/quint
RUN bash /opt/wrq/quint-dist-check.sh
ENV QUINT_HOME=/opt/wrq/quint-home
