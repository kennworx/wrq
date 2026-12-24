# The checkout action needs Node before a project's tools can be installed.
FROM mirror.gcr.io/library/node:22.23.5-trixie-slim@sha256:f0960f8dc047f358e3fb428f36ccba21732194fa5f0cac849f401e63e62fb9e6 AS node
FROM mirror.gcr.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
ARG TARGETARCH
ARG MISE_VERSION
ARG MISE_SHA256
ARG MISE_SHA256_ARM64
ARG NODE_VERSION
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY docker/job-image/wrq-tools-install docker/job-image/wrq-tools-exec docker/job-image/wrq-tools-env /usr/local/bin/
ENV TAR_OPTIONS=--no-same-owner \
    PLAYWRIGHT_BROWSERS_PATH=/opt/wrq/tools/playwright \
    QUINT_HOME=/opt/wrq/tools/quint \
    PUPPETEER_CACHE_DIR=/opt/wrq/tools/puppeteer \
    npm_config_cache=/opt/wrq/tools/npm \
    BUN_INSTALL_CACHE_DIR=/opt/wrq/tools/bun
# Chromium dependencies: playwright-core 1.56.1 install-deps --dry-run chromium, debian13-x64.
RUN apt-get update -qq && apt-get install -y --no-install-recommends \
    build-essential pkg-config libssl-dev git jq util-linux procps curl ca-certificates python3 \
    postgresql-client iproute2 nftables \
    libasound2t64 libatk-bridge2.0-0t64 libatk1.0-0t64 libatspi2.0-0t64 libcairo2 libcups2t64 \
    libdbus-1-3 libdrm2 libgbm1 libglib2.0-0t64 libnspr4 libnss3 libpango-1.0-0 \
    libx11-6 libxcb1 libxcomposite1 libxdamage1 libxext6 libxfixes3 libxkbcommon0 \
    libxrandr2 xvfb fonts-noto-color-emoji fonts-unifont libfontconfig1 libfreetype6 \
    xfonts-scalable fonts-liberation fonts-ipafont-gothic fonts-wqy-zenhei \
    fonts-tlwg-loma-otf fonts-freefont-ttf \
 && mise_arch=$([ "$TARGETARCH" = "arm64" ] && echo arm64 || echo x64) \
 && mise_sha=$([ "$TARGETARCH" = "arm64" ] && echo "${MISE_SHA256_ARM64}" || echo "${MISE_SHA256}") \
 && curl -fsSL "https://github.com/jdx/mise/releases/download/v${MISE_VERSION}/mise-v${MISE_VERSION}-linux-${mise_arch}.tar.gz" -o /tmp/mise.tar.gz \
 && echo "${mise_sha}  /tmp/mise.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/mise.tar.gz -C /usr/local/bin --strip-components=2 mise/bin/mise \
 && test "$(node --version)" = "v${NODE_VERSION}" \
 && mise --version && flock --version \
 && rm -rf /var/lib/apt/lists/* /tmp/mise.tar.gz
