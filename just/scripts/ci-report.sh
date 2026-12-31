#!/usr/bin/env bash
# Build the compact CI report using the shared nextest completeness parser.
set -uo pipefail
cd "$(dirname "$0")/../.." || exit 1
recipe="$1" log="$2" status="$3" seconds="$4"
export LC_ALL=C
tr '\r' '\n' <"$log" | sed "s/$(printf '\033')\[[0-9;?]*[A-Za-z]//g" \
    | awk -v label="$recipe" -v logname="$log" -v status="$status" -v depth=1 \
        -f just/lib/nextest-unrun.awk -f just/lib/ci-report.awk
if [ "$seconds" -lt 60 ]; then took="${seconds}s"; else printf -v took '%dm%02ds' "$((seconds / 60))" "$((seconds % 60))"; fi
if [ "$status" -eq 0 ]; then
    echo "$recipe: passed in $took, log $log"
elif [ "$status" -eq 124 ] && grep -q '^error: CI run exceeded WRQ_CI_TIMEOUT=' "$log"; then
    # ci-run.sh ends a run past WRQ_CI_TIMEOUT with 124 and that line; a job's own 124 stays an exit.
    echo "$recipe: FAILED (timeout) in $took, log $log"
else
    echo "$recipe: FAILED (exit $status) in $took, log $log"
fi
