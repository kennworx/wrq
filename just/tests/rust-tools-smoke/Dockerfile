ARG TOOLS_SMOKE_IMAGE=wrq-job:current
FROM ${TOOLS_SMOKE_IMAGE}
WORKDIR /project
COPY mise.toml mise.lock rust-toolchain.toml ./
COPY just/deps/rust.version ./rust.version
ENV MISE_TRUSTED_CONFIG_PATHS=/project
ENTRYPOINT ["wrq-tools-exec"]
CMD ["bash", "-c", "set -e; SECONDS=0; wrq-tools-install; echo install-seconds=$SECONDS; for tool in rustc cargo clippy-driver rustfmt; do mise exec -- \"$tool\" --version; done; for tool in llvm-cov llvm-profdata; do \"$RUSTUP_HOME/toolchains/$(<rust.version)-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/bin/$tool\" --version; done"]
