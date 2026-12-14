#!/bin/sh
# The entrypoint's argument must precede the job-file command and CLI arguments.
test "$1" = --ruex-shaped
test "$2" = gate
test "$#" -eq 2 || { test "$#" -eq 3 && test "$3" = hold; }
test -c /input
started=$(date +%s)
printf '%s\n' '[step 1 database: started]'
psql "$SHAPED_PG_URL" -X -v ON_ERROR_STOP=1 -Atc "SELECT 'database-ready'" > result.txt
test "$(cat result.txt)" = database-ready
cp result.txt /cache/registry/result.txt
cp result.txt /cache/target/result.txt
touch /exchange/ready
# Tests inspect the live service limits before allowing the successful exit.
if [ "${3:-}" = hold ]; then
    remaining=120
    while [ ! -f /exchange/release ]; do
        test "$remaining" -gt 0
        remaining=$((remaining - 1))
        sleep 1
    done
fi
printf '[step 1 database: passed in %ss]\n' "$(($(date +%s) - started))"
