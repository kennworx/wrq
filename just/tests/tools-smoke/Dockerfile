FROM wrq-job:current
WORKDIR /project
COPY mise.toml mise.lock ./
ENV MISE_TRUSTED_CONFIG_PATHS=/project
CMD ["wrq-tools-install"]
