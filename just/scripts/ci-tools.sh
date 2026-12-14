# shellcheck shell=bash
# Used by local and container recipes alike. Preserve the tool's status through tee.
run_nextest() {
    local status=0
    "$@" 2>&1 | tee tmp/nextest.log || status=$?
    bash just/scripts/nextest-complete.sh tmp/nextest.log || { [ "$status" -ne 0 ] || status=1; }
    if [ "$status" -ne 0 ] && [ -r /sys/fs/cgroup/memory.events ]; then
        cat /sys/fs/cgroup/memory.events >&2
    fi
    echo 'Slowest 20 tests (seconds):'
    sed -E "s/$(printf '\033')\[[0-9;]*m//g" tmp/nextest.log \
        | awk '$1 ~ /^(PASS|FAIL|TIMEOUT|SIGABRT|SIGSEGV)$/ && $2 == "[" { seconds=$3; sub(/s\]$/, "", seconds); if (seconds ~ /^[0-9.]+$/) { $1=$2=$3=""; print seconds, $0 } }' \
        | sort -k1,1nr | awk 'NR <= 20'
    bash just/scripts/slow-tests.sh tmp/nextest.log
    return "$status"
}
