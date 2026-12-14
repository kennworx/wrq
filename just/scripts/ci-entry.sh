#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp
export TMPDIR="$(pwd)/tmp" JUST_TEMPDIR="$(pwd)/tmp"
# Docker transports the two streams independently. Merge before any step runs so
# a result marker cannot overtake nextest's stderr diagnostics and Summary.
exec just "$@" 2>&1
