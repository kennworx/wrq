#!/usr/bin/env bash
# Model nextest's merged command output on stdout and step markers on stderr.
set -euo pipefail
while IFS= read -r line; do
    case "$line" in
        '[step '*) printf '%s\n' "$line" >&2 ;;
        *) printf '%s\n' "$line" ;;
    esac
done <"$CASE_LOG"
exit 100
