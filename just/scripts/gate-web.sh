#!/usr/bin/env bash
# The compact report expects contiguous step output. Replay web's output after
# the other steps, even when they failed, and propagate either failure.
set -euo pipefail
. just/scripts/ci-step.sh
mkdir -p tmp
web() {
    just web-test || return
    if [[ -n "${WRQ_CI_RUN:-}" ]]; then
        bash just/tests/gate-web-test.sh
    fi
}
(step web web) >tmp/gate-web.log 2>&1 &
web_pid=$!
status=0
"$@" || status=$?
web_status=0
wait "$web_pid" || web_status=$?
cat tmp/gate-web.log
if [ "$status" -ne 0 ]; then exit "$status"; fi
exit "$web_status"
