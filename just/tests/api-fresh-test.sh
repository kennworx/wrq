#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
work="$root/tmp/api-fresh-test"
rm -rf "$work"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/fresh"
cp -R crates/wrq-api/src/generated "$work/fresh/"
cp ui/src/api/generated/apiClient.ts "$work/fresh/"
# Reproduce the output, or deliberately make one part stale.
printf '%s\n' '#!/usr/bin/env bash' 'mkdir -p crates/wrq-api/src ui/src/api/generated' 'cp -R "$FRESH/generated" crates/wrq-api/src/' 'cp "$FRESH/apiClient.ts" ui/src/api/generated/' 'case "$STALE" in rust) printf stale > crates/wrq-api/src/generated/api/types.rs ;; ts) printf stale > ui/src/api/generated/apiClient.ts ;; esac' >"$work/bin/just"
chmod +x "$work/bin/just"
for stale in none rust ts; do
    status=0
    PATH="$work/bin:$PATH" FRESH="$work/fresh" STALE="$stale" bash just/scripts/api-fresh-check.sh >"$work/out" 2>&1 || status=$?
    if [ "$stale" = none ]; then
        [ "$status" -eq 0 ] || { echo 'FAIL: fresh output rejected'; exit 1; }
    else
        [ "$status" -ne 0 ] || { echo "FAIL: stale $stale accepted"; exit 1; }
        grep -Fq 'error: generated API is stale; run just api and commit the result' "$work/out"
    fi
done
echo 'api-fresh-test: fresh output accepted and stale Rust and TypeScript rejected'
