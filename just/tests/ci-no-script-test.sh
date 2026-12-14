#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
for retired in just/deps/ci-image-tag just/deps/openspec.version docker.compose/ci.yml docker.compose/ci.Dockerfile; do
    [ ! -e "$retired" ] || { echo "FAIL: retired $retired exists"; exit 1; }
done
if grep -nE 'ci-image-tag|openspec\.version|\.forgejo/ci-image|docker\.compose/ci\.(yml|Dockerfile)|localhost/wrq-ci:' just/scripts/ci-run.sh just/scripts/ci-pins.sh just/scripts/ci-checks.sh just/ci.justfile; then
    echo 'FAIL: live CI recipe references retired image files' >&2; exit 1
fi
[ ! -e just/scripts/ci-pair.sh ] || { echo 'FAIL: retired ci-pair.sh exists'; exit 1; }
if grep -n 'ci-pair\.sh' just/ci.justfile justfile; then echo 'FAIL: recipe references retired ci-pair.sh'; exit 1; fi
for retired in ci-slots-test ci-loss-test ci-stall-test ci-volume-test; do
    [ ! -e "just/tests/$retired.sh" ] || { echo "FAIL: retired $retired.sh exists"; exit 1; }
    if grep -Fn "$retired.sh" just/ci.justfile justfile just/scripts/ci-checks.sh; then echo "FAIL: check references retired $retired.sh"; exit 1; fi
done
for retired in loss-clock loss-docker slots-docker stall-docker volume-docker; do
    [ ! -e "just/tests/ci-output-cases/$retired.sh" ] || { echo "FAIL: retired $retired.sh exists"; exit 1; }
    if grep -Fn "$retired.sh" just/ci.justfile justfile just/scripts/ci-checks.sh; then echo "FAIL: check references retired $retired.sh"; exit 1; fi
done
# The retired direct route must not return, including its admission, cleanup and follower paths.
for retired in 'WRQ_CI_TIMEOUT' 'WRQ_CI_SLOTS' 'WRQ_CI_RUN' 'WRQ_CI_TAG' 'WRQ_CI_CREATED' 'WRQ_CI_SOCKET' 'WRQ_CI_GUARD' 'ci-slot.sh' 'ci-clean.sh' 'ci-guard.sh' 'remote_resources()' 'remove_own()' 'cleanup()' 'check_cap()' 'compose -p' 'logs --follow' 'volume create'; do
    if grep -Fn "$retired" just/scripts/ci-run.sh; then echo "FAIL: retired direct route: $retired"; exit 1; fi
done
work="$PWD/tmp/ci-no-script-test"
rm -rf "$work"
mkdir -p "$work/just/scripts"
cp just/scripts/ci-via.sh "$work/just/scripts/"
# Run a copy with a Docker fake that records any attempt to reach a host.
cp just/scripts/ci-run.sh just/scripts/ci-step.sh "$work/just/scripts/"
mkdir -p "$work/bin"
printf '%s\n' '#!/usr/bin/env bash' 'touch "$DOCKER_CALLED"; exit 99' > "$work/bin/docker"
chmod +x "$work/bin/docker"
for recipe in gate test clippy unknown; do
    status=0
    (cd "$work" && PATH="$work/bin:$PATH" DOCKER_CALLED="$work/docker-called" bash just/scripts/ci-run.sh "$recipe") >"$work/out" 2>&1 || status=$?
    [ "$status" -eq 64 ] || { echo "FAIL: direct $recipe returned $status"; exit 1; }
    [ ! -e "$work/docker-called" ] || { echo "FAIL: direct $recipe reached Docker"; exit 1; }
done
printf '%s\n' '#!/usr/bin/env bash' 'echo called > "$SCRIPT_CALLED"' 'exit 99' > "$work/just/scripts/ci-run.sh"
for recipe in gate test clippy; do
    grep -Fq "bash just/scripts/ci-via.sh $recipe" just/ci.justfile
    status=0
    (cd "$work" && WRQ_CI_VIA=script SCRIPT_CALLED="$work/called" bash just/scripts/ci-via.sh "$recipe") >"$work/out" 2>&1 || status=$?
    [ "$status" -eq 64 ] || { echo "FAIL: $recipe script route returned $status"; exit 1; }
    grep -Fq "$recipe cannot run via script" "$work/out"
    [ ! -e "$work/called" ] || { echo "FAIL: script was invoked"; exit 1; }
done
echo 'ci-no-script-test: all CI recipes reject the script route'
