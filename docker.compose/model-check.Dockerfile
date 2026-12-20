FROM mirror.gcr.io/library/rust:1.99.1@sha256:8a4e90c7946b74626488b1446f712c0fe0ed1a596cbd3d871684bc9c5433ae07 AS tlx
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
RUN cargo build --release --locked -p tlx && cp target/release/tlx /usr/local/bin/tlx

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

FROM mirror.gcr.io/library/rust:1.99.1@sha256:8a4e90c7946b74626488b1446f712c0fe0ed1a596cbd3d871684bc9c5433ae07 AS wrq
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY just/deps/tlx.rev just/deps/tlx.repo just/deps/quint.rev just/deps/apalache.version just/deps/job-image just/deps/
COPY docker.compose docker.compose
COPY docker/job-image docker/job-image
COPY just/scripts just/scripts
COPY .wrq.toml ./
ENV CARGO_BUILD_JOBS=4
RUN cargo build --release --locked --bin wrq && cp target/release/wrq /usr/local/bin/wrq

FROM mirror.gcr.io/library/eclipse-temurin:25-jre
RUN apt-get update && apt-get install -y --no-install-recommends gcc libc6-dev \
 && rm -rf /var/lib/apt/lists/*
COPY --from=tlx /usr/local/bin/tlx /opt/wrq/tlx
COPY --from=wrq /usr/local/bin/wrq /usr/local/bin/wrq
COPY --from=quint /usr/local/bin/node /usr/local/bin/node
COPY --from=quint /src/quint /opt/quint
COPY --from=quint /dist/apalache /opt/wrq/quint-home/apalache-dist-0.62.4/apalache
COPY just/deps/tlx.rev just/deps/quint.rev just/deps/apalache.version /opt/wrq/
COPY just/scripts/quint-dist-check.sh /opt/wrq/quint-dist-check.sh
COPY jars/ /opt/wrq/jars/
COPY docker.compose/jars.sha256 /opt/wrq/jars/sha256
RUN cd /opt/wrq/jars && sha256sum -c sha256 \
 && ln -s /opt/quint/dist/src/cli.js /opt/wrq/quint \
 && bash /opt/wrq/quint-dist-check.sh
ENV CC=gcc TLX_CACHE=/job/state/tlx-cache QUINT_HOME=/opt/wrq/quint-home
WORKDIR /job
RUN mkdir -p /job/state
CMD ["wrq", "exec", "/job"]
