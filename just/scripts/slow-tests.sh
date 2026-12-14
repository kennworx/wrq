#!/usr/bin/env bash
# `slow-tests.sh <nextest log>`: the tests of the log that ran over the soft limit of 5 s, slowest first, once each
# (nextest prints a terminated or failed test again in its recap), and how many ran over the hard limit of 10 s. Read from
# the final status lines, so it needs no profile: a slow test alone never fails the gate, the list only makes one visible.
set -euo pipefail
rows=$(sed -E "s/$(printf '\033')\[[0-9;]*m//g" "$1" | awk '
    $1 ~ /^(PASS|FAIL|TIMEOUT|SIGABRT|SIGSEGV)$/ && $2 == "[" {
        seconds = $3; sub(/s\]$/, "", seconds)
        if (seconds !~ /^[0-9.]+$/ || seconds + 0 <= 5) next
        name = $0; sub(/^ *[A-Z]+ +\[ *[0-9.]+s\] +\( *[0-9]+\/[0-9]+\) +/, "", name)
        key = $1 " " name
        if (!(key in secs)) { secs[key] = seconds + 0; status[key] = $1; test[key] = name }
    }
    END { for (key in secs) printf "%.3f %s %s\n", secs[key], status[key], test[key] }' | sort -k1,1nr)
head='Slow tests (over 5 s soft limit, 10 s hard limit):'
if [ -z "$rows" ]; then
    echo "$head none"
    exit 0
fi
echo "$head $(awk 'END { print NR }' <<<"$rows") over 5 s, $(awk '$1 > 10 { n++ } END { print n + 0 }' <<<"$rows") over 10 s"
awk '{ seconds = $1; status = $2; $1 = $2 = ""; sub(/^  /, ""); printf "%8.3f s  %-7s  %s\n", seconds, status, $0 }' <<<"$rows"
