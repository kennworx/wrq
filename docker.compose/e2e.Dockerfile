# The guest boots from a fresh disk without host mounts or credentials.
# Only the nested gate's caches live on a second, project-specific disk.
ARG CI_BASE_IMAGE=wrq-job:current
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

# For GitHub, stop at this stage on an operator-provided Actions runner base.
# Container root maps to the unprivileged user running the rootless engine.
FROM ${CI_BASE_IMAGE} AS vm
USER root
# The runner base may reserve /tmp for its listener. Give apt's sandbox
# access only while installing packages, before any JIT config is present.
RUN mode=$(stat -c %a /tmp) && chmod 1777 /tmp \
 && apt-get update -qq && apt-get install -y --no-install-recommends qemu-system-x86 seabios e2fsprogs \
 && rm -rf /var/lib/apt/lists/* && chmod "$mode" /tmp
COPY --from=guest / /guest/
COPY --from=base / /base/
ENV RUNNER_ALLOW_RUNASROOT=1

FROM vm
COPY . /work
WORKDIR /work
ENTRYPOINT ["bash", "just/scripts/e2e-entry.sh"]
