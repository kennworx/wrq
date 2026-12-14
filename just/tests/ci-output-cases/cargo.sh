#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" >"$FAKE_CALLS"
cat "$CASE_LOG"
