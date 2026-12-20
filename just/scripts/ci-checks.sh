#!/usr/bin/env bash
set -euo pipefail
jobs=${WRQ_CHECKS_JOBS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4)}
printf '%s\0' \
    'bash just/scripts/ci-pins.sh' \
    'bash just/tests/mise-version-check-test.sh' \
    'bash just/tests/job-image-pins-test.sh' \
    'bash just/tests/job-image-build-test.sh' \
    'bash just/tests/image-version-test.sh' \
    'bash just/tests/image-version-build-test.sh' \
    'bash just/tests/image-version-retry-test.sh' \
    'bash just/tests/wrq-coverage-tools-test.sh' \
    'bash just/tests/coverage-profiles-test.sh' \
    'node --test just/tests/io-writers-test.ts' \
    'bash just/tests/release-tools-test.sh' \
    'bash just/tests/release-tools-smoke-test.sh' \
    'bash just/tests/rust-tools-pin-test.sh' \
    'bash just/tests/rust-tools-test.sh' \
    'bash just/tests/rust-entry-restore-test.sh' \
    'bash just/tests/rust-entry-heal-test.sh' \
    'bash just/tests/job-entry-heal-test.sh' \
    'bash just/tests/tools-contract-test.sh' \
    'bash just/tests/tools-namespace-test.sh' \
    'bash just/tests/tools-namespace-mise-test.sh' \
    'bash just/tests/rust-tools-fail-closed-test.sh' \
    'bash just/tests/rust-stage-cleanup-test.sh' \
    'bash just/tests/rust-tools-legacy-test.sh' \
    'bash just/tests/rust-tools-selective-test.sh' \
    'bash just/tests/rust-tools-concurrent-test.sh' \
    'timeout 10s bash just/tests/rust-gate-start-race-test.sh && timeout 10s bash just/tests/rust-gate-start-race-test.sh handoff' \
    'bash just/tests/rust-tools-record-test.sh' \
    'bash just/tests/rust-tools-partial-test.sh' \
    'bash just/tests/rust-tools-listing-test.sh' \
    'bash just/tests/rust-tools-smoke-test.sh' \
    'bash just/tests/npm-tools-pin-test.sh' \
    'bash just/tests/npm-tools-test.sh' \
    'bash just/tests/mise-aube-test.sh' \
    'bash just/tests/cargo-tools-test.sh' \
    'bash just/tests/mise-npm-layout-test.sh' \
    'bash just/tests/npm-tools-smoke-test.sh' \
    'bash just/tests/api-tools-test.sh' \
    'bash just/tests/api-generated-test.sh' \
    'bash just/tests/api-fresh-test.sh' \
    'cargo fmt --all --check' \
    'just large-files' \
    'bash just/tests/ci-output-test.sh' \
    'bash just/tests/openspec-test.sh' \
    'bash just/tests/lock-test.sh' \
    'bash just/tests/ci-slot-test.sh' \
    'bash just/tests/ci-cpuset-test.sh' \
    'bash just/tests/clippy-generic-test.sh' \
    'bash just/tests/test-generic-test.sh' \
    'bash just/tests/gate-generic-test.sh' \
    'bash just/tests/gate-main-status-test.sh' \
    'bash just/tests/runner-version-entry-test.sh' \
    'bash just/tests/ci-no-script-test.sh' \
    'bash just/tests/ci-via-test.sh' \
    'bash just/tests/model-check-image-test.sh' \
    'node --test just/tests/model-image-inputs-test.ts' \
    'bash just/tests/quint-dist-test.sh' \
    'bash just/tests/ci-signal-test.sh' \
    'bash just/tests/ci-leaks-test.sh' \
    'bash just/tests/no-docker-check-test.sh' \
    'node --test just/tests/models-results-test.ts' \
    'node --test just/tests/web-inputs-test.ts' \
    'bash just/tests/slow-tests-test.sh' \
    'bash just/tests/e2e-test.sh' \
    'bash just/tests/e2e-legacy-ci-test.sh' \
    'bash just/tests/runner-image-pins-test.sh' \
    'bash just/tests/runner-test.sh' \
    'bash just/tests/runner-restart-test.sh' \
    'bash just/tests/dev-test.sh' \
    | xargs -0 -P "$jobs" -I {} bash -euo pipefail -c '{}'
echo 'pins, formatting, large files and CI output checked'
