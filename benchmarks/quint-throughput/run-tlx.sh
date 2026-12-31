#!/bin/bash
# run-tlx.sh <label> <dir> <module> <cfg> <workers> [-I lib]...: one tlx run as wrq starts it.
set -u
label=$1 dir=$2 module=$3 cfg=$4 workers=$5; shift 5
mkdir -p /m/out; rm -rf /m/meta/$label
export TLX_CACHE=/m/tlx-cache/$label; rm -rf "$TLX_CACHE"
cd "$dir"
cpu0=$(awk '/usage_usec/{print $2}' /sys/fs/cgroup/cpu.stat)
start=$(date +%s%N)
timeout ${TLX_BOUND:-540} /opt/wrq/tlx check "$module" -config "$cfg" -workers "$workers" -maxmem 10000M -metadir /m/meta/$label -stats -progress "$@" > /m/out/$label.log 2>&1
code=$?
end=$(date +%s%N)
cpu1=$(awk '/usage_usec/{print $2}' /sys/fs/cgroup/cpu.stat)
echo "exit=$code wall_ms=$(( (end - start) / 1000000 )) cpu_ms=$(( (cpu1 - cpu0) / 1000 )) cpus=$(cat /sys/fs/cgroup/cpuset.cpus.effective)" >> /m/out/$label.log
grep -vE '^Progress' /m/out/$label.log | tail -25
