#!/usr/bin/env bash
set -euo pipefail
root=$(pwd)
mkdir -p tmp
work=$(mktemp -d "$root/tmp/api-fresh.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
# CI job trees do not contain .git. Snapshot the submitted output in a clean copy.
tar --exclude=./.git --exclude=./tmp --exclude=./target --exclude='*/node_modules' -cf - . | tar -xf - -C "$work"
cd "$work"
git init -q
git add -f crates/wrq-api/src/generated ui/src/api/generated/apiClient.ts
rm -rf crates/wrq-api/src/generated ui/src/api/generated/apiClient.ts
just api
git add -N -f --all crates/wrq-api/src/generated ui/src/api/generated/apiClient.ts
# r[verify client.api-contracts]
git diff --exit-code -- crates/wrq-api/src/generated ui/src/api/generated/apiClient.ts || {
    echo 'error: generated API is stale; run just api and commit the result' >&2
    exit 1
}
