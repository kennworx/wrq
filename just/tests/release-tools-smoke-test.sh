#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/release-smoke-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin"
printf '#!/bin/sh\nexit 0\n' > "$work/bin/wrq-tools-install"
printf '%s\n' '#!/bin/sh' 'shift 2' 'if [ "$1" = cargo-llvm-cov ] && [ "${2:-}" != llvm-cov ]; then echo "llvm-cov subcommand missing" >&2; exit 1; fi' 'printf "%s\n" "$*" >> "$SMOKE_CALLS"' > "$work/bin/mise"
chmod +x "$work/bin/"*
command=$(grep '^CMD ' just/tests/release-tools-smoke/Dockerfile | cut -c5- | jq -r '.[2]')
SMOKE_CALLS="$work/calls" PATH="$work/bin:$PATH" bash -c "$command"
grep -Fx 'cargo-llvm-cov llvm-cov --version' "$work/calls" >/dev/null
for tool in cargo-nextest cargo-crap sccache just; do grep -Fx "$tool --version" "$work/calls" >/dev/null; done
[ "$(wc -l < "$work/calls")" -eq 5 ]
printf 'smoke version calls passed\n'
