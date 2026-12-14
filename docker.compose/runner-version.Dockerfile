FROM wrq-job:current
COPY just/scripts/runner-version-build.sh just/scripts/runner-version-manifest.sh /usr/local/share/wrq-build/
COPY docker/job-image/wrq-tools-install docker/job-image/wrq-tools-env /usr/local/share/wrq-build/
RUN chmod +x /usr/local/share/wrq-build/runner-version-build.sh
