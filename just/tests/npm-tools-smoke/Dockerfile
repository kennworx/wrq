FROM wrq-job:current
WORKDIR /project
COPY mise.toml mise.lock ./
COPY just/scripts/project-tools.sh ./just/scripts/project-tools.sh
COPY just/tests/npm-tools-smoke/smoke.sh ./just/tests/npm-tools-smoke/smoke.sh
ENV MISE_TRUSTED_CONFIG_PATHS=/project
CMD ["bash", "just/tests/npm-tools-smoke/smoke.sh"]
