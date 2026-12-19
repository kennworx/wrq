FROM mirror.gcr.io/library/rust:1.99@sha256:044749a776b68020753ae10781cf17230ca569ef6784cf0d19add9d14f60b6c8 AS tlx
COPY just/deps/tlx.rev just/deps/tlx.repo /
RUN git init --quiet /src/tlx \
 && git -C /src/tlx remote add origin "$(cat /tlx.repo)" \
 && for attempt in 1 2 3 4 5; do git -C /src/tlx fetch --quiet --depth 1 origin "$(cat /tlx.rev)" && break; [ "$attempt" -lt 5 ] || exit 1; sleep 5; done \
 && git -C /src/tlx checkout --quiet FETCH_HEAD
WORKDIR /src/tlx
ENV CARGO_BUILD_JOBS=4
RUN rustup toolchain install 1.93.0 --profile minimal
ENV RUSTUP_TOOLCHAIN=1.93.0
RUN cargo fetch --locked
RUN --mount=type=cache,id=wrq-tla-tlx-target-v2,target=/src/tlx/target \
    cargo build --release --locked -p tlx && cp target/release/tlx /usr/local/bin/tlx

FROM mirror.gcr.io/library/rust:1.99@sha256:044749a776b68020753ae10781cf17230ca569ef6784cf0d19add9d14f60b6c8 AS wrq
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY just/deps/tlx.rev just/deps/tlx.repo just/deps/quint.rev just/deps/apalache.version just/deps/job-image just/deps/
COPY docker.compose docker.compose
COPY docker/job-image docker/job-image
COPY just/scripts just/scripts
COPY .wrq.toml ./
ENV CARGO_BUILD_JOBS=4
RUN --mount=type=cache,id=wrq-tla-registry-v2,target=/usr/local/cargo/registry \
    --mount=type=cache,id=wrq-tla-wrq-target,target=/src/target \
    cargo build --release --locked --bin wrq && cp target/release/wrq /usr/local/bin/wrq

FROM mirror.gcr.io/library/eclipse-temurin:25-jre
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev \
 && rm -rf /var/lib/apt/lists/*
COPY --from=tlx /usr/local/bin/tlx /opt/wrq/tlx
COPY --from=wrq /usr/local/bin/wrq /usr/local/bin/wrq
COPY just/deps/tlx.rev /opt/wrq/tlx.rev
COPY jars/ /opt/wrq/jars/
COPY docker.compose/jars.sha256 /opt/wrq/jars/sha256
RUN cd /opt/wrq/jars && sha256sum -c sha256
ENV CC=gcc TLX_CACHE=/job/state/tlx-cache
WORKDIR /job
RUN mkdir -p /job/state
CMD ["wrq", "exec", "/job"]
