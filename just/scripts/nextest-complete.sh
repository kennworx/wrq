#!/usr/bin/env bash
# A successful exit alone does not prove that nextest scheduled every selected test.
set -euo pipefail
sed -E "s/$(printf '\033')\[[0-9;]*m//g" "$1" | awk -v check_complete=1 -f "$(dirname "$0")/../lib/nextest-unrun.awk"
