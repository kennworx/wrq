#!/usr/bin/env bash
# Use the same toolchain and compiler cache for direct and GitHub VM jobs.
set -euo pipefail
cd /work
export MISE_TRUSTED_CONFIG_PATHS=/work WRQ_TOOLS_PROJECT=wrq
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/work/target
export RUSTC_WRAPPER=sccache SCCACHE_DIR=/var/cache/sccache SCCACHE_CACHE_SIZE=40G
exec wrq-tools-exec bash -ec '
    wrq-tools-install
    exec bash docker/job-image/wrq-tools-install --exec "$@"
' e2e "$@"
