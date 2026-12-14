#!/usr/bin/env bash
# Compose config resolves build args without a daemon or an image build.
set -euo pipefail
cd "$(dirname "$0")/../.."
export WRQ_JOB_ID=candidate-fixture
unset CI_BASE_IMAGE
base() {
    docker compose --env-file /dev/null -f docker.compose/clippy.yml config --format json job |
        jq -er '.services.job.build.args.CI_BASE_IMAGE'
}
[[ $(base) == wrq-job:current ]] || { echo 'missing default build argument' >&2; exit 1; }
candidate="wrq-job:$(bash just/scripts/ci-pins.sh --job-image-tag)"
[[ $(CI_BASE_IMAGE="$candidate" base) == "$candidate" ]] || { echo 'candidate did not reach build arguments' >&2; exit 1; }
grep -Fxq 'FROM ${CI_BASE_IMAGE}' docker.compose/clippy.Dockerfile
[[ $(base) == wrq-job:current ]]
echo 'Compose resolves the candidate for one job and keeps current as the default'
