ARG CI_BASE_IMAGE=wrq-job:current
FROM ${CI_BASE_IMAGE}
COPY . /work
WORKDIR /work
ENV MISE_TRUSTED_CONFIG_PATHS=/work
# The project entry selects the tools namespace before running the installer or mise.
ENTRYPOINT ["bash", "just/scripts/clippy-entry.sh"]
