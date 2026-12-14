#!/usr/bin/env bash
# Exercise the same quiet command used by every public recipe, including signal forwarding.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp/ci-signals/just/scripts tmp/ci-signals/just/lib
cp just/scripts/ci-{quiet,step,report}.sh tmp/ci-signals/just/scripts/
cp just/lib/ci-report.awk just/lib/nextest-unrun.awk tmp/ci-signals/just/lib/
for signal in TERM INT HUP; do
    case "$signal" in TERM) want=143 ;; INT) want=130 ;; HUP) want=129 ;; esac
    rm -f tmp/ci-signals/started
    set -m
    (cd tmp/ci-signals && exec env -u WRQ_CI_DEPTH -u GITHUB_ACTIONS bash just/scripts/ci-quiet.sh signal bash -c '
        source just/scripts/ci-step.sh
        step checks true
        trap "exit 143" TERM
        trap "exit 130" INT
        trap "exit 129" HUP
        touch started
        sleep 30 &
        wait $!') >tmp/ci-signals/out 2>&1 &
    pid=$!
    set +m
    # A bounded rendezvous, not an external-service wait.
    for ((n=0; n<100; n++)); do
        [ ! -f tmp/ci-signals/started ] || break
        sleep 0.05
    done
    kill -s "$signal" -- "-$pid"
    status=0
    wait "$pid" || status=$?
    [ "$status" = "$want" ] || { cat tmp/ci-signals/out; exit 1; }
    grep -Fq "signal: FAILED (exit $want)" tmp/ci-signals/out
    grep -Fq 'signal checks: passed' tmp/ci-signals/out
done
echo 'ci-signal-test: TERM, INT and HUP passed'
