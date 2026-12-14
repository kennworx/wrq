#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/npm-smoke-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/packages/lib/node_modules/@typespec/http" "$work/packages/node_modules/@martynovs/typespec-rust-api"
printf '#!/bin/sh\nexit 0\n' > "$work/bin/wrq-tools-install"
printf '%s\n' '#!/bin/sh' 'if [ "$1" = where ]; then printf "%s\n" "$SMOKE_ROOT/packages"; else shift 2; printf "%s\n" "$*" >> "$SMOKE_ROOT/calls"; fi' > "$work/bin/mise"
chmod +x "$work/bin/"*
printf '{"name":"@typespec/http","version":"1.18.0"}\n' > "$work/packages/lib/node_modules/@typespec/http/package.json"
printf '{"name":"@martynovs/typespec-rust-api","version":"0.2.0"}\n' > "$work/packages/node_modules/@martynovs/typespec-rust-api/package.json"
SMOKE_ROOT="$work" PATH="$work/bin:$PATH" bash just/tests/npm-tools-smoke/smoke.sh > "$work/output"
for tool in node npm npx openspec tsp; do grep -Fx "$tool --version" "$work/calls" >/dev/null; done
test "$(wc -l < "$work/calls")" = 5
grep -F '@typespec/http' "$work/output" >/dev/null
grep -F '@martynovs/typespec-rust-api' "$work/output" >/dev/null
printf 'Node and npm smoke commands passed\n'
