# The guest contains no host mounts, CI caches or credentials. Only the source and
# the nextest archive are copied into its disk before boot.
FROM mirror.gcr.io/library/docker:28-cli@sha256:625d9431a9f54c5a2bc90f24f0e1c3d55b1349fd857dd85035f98c2c9acbdd4d AS cli
# Use the host's promoted base, not a second registry lookup for a mutable tag.
FROM wrq-job:current AS base
FROM base AS guest
RUN env | grep -E '^(TAR_OPTIONS|PLAYWRIGHT_BROWSERS_PATH|QUINT_HOME|PUPPETEER_CACHE_DIR|npm_config_cache|BUN_INSTALL_CACHE_DIR)=' >/etc/gate-base.env
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    linux-image-cloud-amd64 initramfs-tools systemd-sysv dbus-user-session \
    docker.io podman crun uidmap slirp4netns passt netavark aardvark-dns kmod \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 1100 --create-home proof \
 && mkdir -p /etc/systemd/system/user@1100.service.d \
 && printf '[Service]\nDelegate=cpu cpuset io memory pids\n' >/etc/systemd/system/user@1100.service.d/controllers.conf \
 && systemctl disable docker.socket docker.service \
 && printf 'nameserver 10.0.2.3\n' >/etc/guest-resolv.conf
COPY --from=cli /usr/local/bin/docker /usr/local/bin/docker
COPY --from=cli /usr/local/libexec/docker/cli-plugins/docker-compose /usr/local/libexec/docker/cli-plugins/docker-compose
COPY docker.compose/e2e.service /etc/systemd/system/e2e.service
RUN systemctl enable e2e.service

FROM wrq-job:current
RUN apt-get update -qq && apt-get install -y --no-install-recommends qemu-system-x86 seabios e2fsprogs \
 && rm -rf /var/lib/apt/lists/*
COPY --from=guest / /guest/
COPY --from=base / /base/
COPY . /work
WORKDIR /work
ENV MISE_TRUSTED_CONFIG_PATHS=/work
ENTRYPOINT ["wrq-tools-exec", "bash", "-ec", "wrq-tools-install; exec bash docker/job-image/wrq-tools-install --exec \"$@\"", "e2e"]
