#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work="$PWD/tmp/clippy-generic-test"
rm -rf "$work"
mkdir -p "$work"
awk '/^\[jobs.clippy\]/{p=1;next} /^\[jobs\./{p=0} p' .wrq.toml > "$work/job"
grep -Fx 'tools = true' "$work/job"
grep -Fx 'compose = "docker.compose/clippy.yml"' "$work/job"
grep -Fx 'ARG CI_BASE_IMAGE=wrq-job:current' docker.compose/clippy.Dockerfile
grep -Fx 'FROM ${CI_BASE_IMAGE}' docker.compose/clippy.Dockerfile
grep -F 'CI_BASE_IMAGE: ${CI_BASE_IMAGE:-wrq-job:current}' docker.compose/clippy.yml
grep -F 'dockerfile: docker.compose/clippy.Dockerfile' docker.compose/clippy.yml
grep -Fx 'WORKDIR /work' docker.compose/clippy.Dockerfile
grep -Fx 'ENTRYPOINT ["bash", "just/scripts/clippy-entry.sh"]' docker.compose/clippy.Dockerfile
for compose in docker.compose/{clippy,runner-version}.yml; do
    [ "$(grep -F 'cargo-registry:' "$compose" | grep -F '      - ')" = '      - cargo-registry:/opt/wrq/tools/projects/wrq/cargo/registry' ]
    grep -Fx '      - sccache:/var/cache/sccache' "$compose"
done
source just/tests/generic-entry-fixture.sh
check_generic_entry clippy
status=0
WRQ_CI_VIA=script WRQ_CI_FORBID_SCRIPT=0 bash just/scripts/ci-via.sh clippy > "$work/out" 2>&1 || status=$?
[ "$status" -eq 64 ] && grep -F 'clippy cannot run via script' "$work/out"
mkdir -p "$work/just/scripts"
cp just/scripts/ci-run.sh just/scripts/ci-step.sh "$work/just/scripts/"
printf '%s\n' '#!/usr/bin/env bash' 'exit 99' > "$work/bin/docker"
chmod +x "$work/bin/docker"
status=0
(cd "$work" && PATH="$work/bin:$PATH" WRQ_CI_FORBID_SCRIPT=0 bash just/scripts/ci-run.sh clippy) > "$work/out" 2>&1 || status=$?
[ "$status" -eq 64 ] && grep -F 'clippy cannot run via script' "$work/out"
echo 'clippy-generic-test: generic job and script refusal'
