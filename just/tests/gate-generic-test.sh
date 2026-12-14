#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work="$PWD/tmp/gate-generic-test"
mkdir -p "$work"
awk '/^\[jobs.gate\]/{p=1;next} /^\[jobs\./{p=0} p' .wrq.toml > "$work/job"
grep -Fx 'tools = true' "$work/job"
grep -Fx 'compose = "docker.compose/clippy.yml"' "$work/job"
grep -Fx 'command = ["gate"]' "$work/job"
grep -Fx 'volumes = ["cargo-registry", "sccache", "pnpm-store"]' "$work/job"
grep -Fx '      - tmp:/work/tmp' docker.compose/clippy.yml
grep -Fx '  tmp: {}' docker.compose/clippy.yml
grep -Fx '      WRQ_CI_RUN: ${WRQ_JOB_ID}' docker.compose/clippy.yml
grep -Fx 'ARG CI_BASE_IMAGE=wrq-job:current' docker.compose/clippy.Dockerfile
grep -Fx 'FROM ${CI_BASE_IMAGE}' docker.compose/clippy.Dockerfile
source just/tests/generic-entry-fixture.sh
check_generic_entry gate
echo 'gate-generic-test: generic job and install ordering'
