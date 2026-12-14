#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work="$PWD/tmp/job-image-build-test"
rm -rf "$work"
mkdir -p "$work/bin"
printf '%s\n' '#!/usr/bin/env bash' 'printf "%s\n" "$*" >> "$CALLS"' '[ "$1" != --context ] || shift 2' 'case "$1" in info) echo amd64 ;; image) [[ "${EXISTS:-0}" = 1 ]] ;; build) [[ "${FAIL_BUILD:-0}" = 0 ]] ;; tag) exit 0 ;; *) exit 99 ;; esac' > "$work/bin/docker"
chmod +x "$work/bin/docker"
export WRQ_IMAGE_VERSION=0.1.0-1795514291
CALLS="$work/calls" PATH="$work/bin:$PATH" WRQ_CI_DOCKER_CONTEXT=fake just ci image >"$work/out" 2>&1 || { cat "$work/out"; exit 1; }
source just/deps/job-image
grep -Fq -- "--platform linux/amd64" "$work/calls"
grep -Fq -- "-t localhost/$name:$tag" "$work/calls"
grep -Fq -- "tag localhost/$name:$tag localhost/$name:selected" "$work/calls"
grep -Fq -- "tag localhost/$name:selected localhost/$name:current" "$work/calls"
: >"$work/calls"
if EXISTS=1 CALLS="$work/calls" PATH="$work/bin:$PATH" WRQ_CI_DOCKER_CONTEXT=fake just ci image >"$work/out" 2>&1; then echo 'FAIL: existing image accepted'; exit 1; fi
if grep -Eq ' (build|tag) ' "$work/calls"; then echo 'FAIL: existing image changed'; exit 1; fi
: >"$work/calls"
if FAIL_BUILD=1 CALLS="$work/calls" PATH="$work/bin:$PATH" WRQ_CI_DOCKER_CONTEXT=fake just ci image >"$work/out" 2>&1; then echo 'FAIL: failed build accepted'; exit 1; fi
if grep -Fq ' tag ' "$work/calls"; then echo 'FAIL: failed build moved alias'; exit 1; fi
: >"$work/calls"
CALLS="$work/calls" PATH="$work/bin:$PATH" WRQ_CI_DOCKER_CONTEXT=fake just ci image --build-only >"$work/out" 2>&1 || { cat "$work/out"; exit 1; }
grep -Fq -- "-t localhost/$name:$tag" "$work/calls"
if grep -Eq ' tag .*:(current|selected)$' "$work/calls"; then echo 'FAIL: candidate build moved alias'; exit 1; fi
echo 'job-image-build-test: content tag, alias and build-only mode checked'
