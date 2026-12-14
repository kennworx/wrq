FROM wrq-job:current
WORKDIR /project
COPY mise.toml mise.lock ./
ENV MISE_TRUSTED_CONFIG_PATHS=/project
CMD ["bash", "-c", "set -e; SECONDS=0; wrq-tools-install; echo install-seconds=$SECONDS; mise exec -- cargo-llvm-cov llvm-cov --version; for tool in cargo-nextest cargo-crap sccache just; do mise exec -- \"$tool\" --version; done"]
