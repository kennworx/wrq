FROM mirror.gcr.io/library/node:22-bookworm-slim@sha256:e9f565d32859f0cbfb52125eafe8be39390f24dac302dc3cdf566e8ba3ab21ee AS ui
WORKDIR /ui
RUN corepack enable
COPY ui/package.json ui/pnpm-lock.yaml ui/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY ui/ ./
RUN pnpm build

FROM mirror.gcr.io/library/rust:1.99-bookworm@sha256:e6f2cff35d0f309acf8433b4f05878ed77092602c5065cc81801177da0bb3a9c AS compile
WORKDIR /work
COPY . .
RUN cargo build --locked --release -p wrq-coordinator --features fixtures --example wrq-fixture-server

FROM mirror.gcr.io/library/debian:bookworm-slim@sha256:734a72b3d6142a71993b4bc580ca01d8ca687f77a2c422d96a961d3376b179bc AS server
COPY --from=compile /work/target/release/examples/wrq-fixture-server /usr/local/bin/
COPY --from=ui /ui/dist /app/ui
CMD ["sh", "-c", "mkdir -p /fixture && cp -R /app/ui /fixture/ui && exec wrq-fixture-server /fixture 0.0.0.0:8080"]

FROM mcr.microsoft.com/playwright:v1.52.0-noble@sha256:a021500a801bab0611049217ffad6b9697d827205c15babb86a53bc1a61c02d5 AS browser
WORKDIR /app
RUN npm install --no-save playwright@1.52.0
COPY just/lib/shots.js just/lib/shots-updates.js just/lib/shots-header.js just/lib/shots-phone.js /app/
CMD ["node", "-e", "setInterval(() => {}, 2147483647)"]
