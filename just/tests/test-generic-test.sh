#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work="$PWD/tmp/test-generic-test"
rm -rf "$work"
mkdir -p "$work"
awk '/^\[jobs.test\]/{p=1;next} /^\[jobs\./{p=0} p' .wrq.toml > "$work/job"
grep -Fx 'tools = true' "$work/job"
grep -Fx 'compose = "docker.compose/clippy.yml"' "$work/job"
grep -Fx 'command = ["test", "-E"]' "$work/job"
grep -Fx 'ARG CI_BASE_IMAGE=wrq-job:current' docker.compose/clippy.Dockerfile
grep -Fx 'FROM ${CI_BASE_IMAGE}' docker.compose/clippy.Dockerfile
grep -F 'NEXTEST_TEST_THREADS: "8"' docker.compose/clippy.yml
source just/tests/generic-entry-fixture.sh
check_generic_entry test -E 'test(x) & package(wrq-core)'
status=0
WRQ_CI_VIA=script WRQ_CI_FORBID_SCRIPT=0 bash just/scripts/ci-via.sh test 'test(x)' > "$work/out" 2>&1 || status=$?
[ "$status" -eq 64 ] && grep -F 'test cannot run via script' "$work/out"
mkdir -p "$work/just/scripts"
cp just/scripts/ci-run.sh just/scripts/ci-step.sh "$work/just/scripts/"
printf '%s\n' '#!/usr/bin/env bash' 'exit 99' > "$work/bin/docker"
chmod +x "$work/bin/docker"
status=0
(cd "$work" && PATH="$work/bin:$PATH" WRQ_CI_FORBID_SCRIPT=0 bash just/scripts/ci-run.sh test 'test(x)') > "$work/out" 2>&1 || status=$?
[ "$status" -eq 64 ] && grep -F 'test cannot run via script' "$work/out"
echo 'test-generic-test: generic job and script refusal'
