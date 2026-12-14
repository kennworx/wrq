#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp
work="$(mktemp -d "$PWD/tmp/quint-dist-test-XXXXXX")"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/quint-home/apalache-dist-1/apalache/bin"
printf '#!/bin/sh\n' > "$work/quint-home/apalache-dist-1/apalache/bin/apalache-mc"
chmod +x "$work/quint-home/apalache-dist-1/apalache/bin/apalache-mc"
printf '1\n' > "$work/apalache.version"
bash just/scripts/quint-dist-check.sh "$work"
printf '2\n' > "$work/apalache.version"
if bash just/scripts/quint-dist-check.sh "$work" 2>/dev/null; then
    printf 'error: missing pinned Apalache distribution was accepted\n' >&2
    exit 1
fi
printf 'quint-dist-test: matching pin accepted and mismatched pin refused\n'
