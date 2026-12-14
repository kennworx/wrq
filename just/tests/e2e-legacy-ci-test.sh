#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
# The ruex-shaped fixture has its own similarly named files; only wrq's retired files are forbidden.
if grep -nE 'include_str!\("[^"]*docker\.compose/ci\.yml"\)|source\.join\("docker\.compose/ci\.(yml|Dockerfile)"\)|tree\.join\("docker\.compose/ci\.yml"\)|localhost/wrq-ci:' \
    crates/wrq-runner/src/core/tests/runner_e2e_tests.rs crates/wrq-runner/tests/support/docker_e2e.rs crates/wrq-cli/tests/support/dogfood_e2e.rs just/scripts/e2e.sh; then
    echo 'e2e tests must not use wrq legacy CI image files' >&2
    exit 1
fi
if grep -nE 'docker\.compose/ci\.(yml|Dockerfile)|wrq-ci:' crates/wrq-cli/tests/support/dogfood_e2e.rs crates/wrq-runner/tests/support/docker_e2e.rs; then
    echo 'dogfood e2e tests must not name retired CI files' >&2
    exit 1
fi
