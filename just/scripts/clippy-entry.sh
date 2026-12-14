#!/usr/bin/env bash
set -euo pipefail
exec env WRQ_TOOLS_PROJECT=wrq wrq-tools-exec bash -ec '
    wrq-tools-install
    exec bash docker/job-image/wrq-tools-install --exec bash just/scripts/ci-entry.sh "$@"
' bash "$@"
