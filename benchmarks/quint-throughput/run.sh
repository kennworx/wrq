#!/bin/bash
# run.sh <label> <dir> <module> <cfg> <workers> [extra TLC options...]: one TLC run as wrq starts it.
set -u
label=$1 dir=$2 module=$3 cfg=$4 workers=$5; shift 5
mkdir -p /m/out; rm -rf /m/meta/$label
cd "$dir"
cpu0=$(awk '/usage_usec/{print $2}' /sys/fs/cgroup/cpu.stat)
start=$(date +%s%N)
java -Xmx10752m -XX:+UseParallelGC ${JAVA_EXTRA:-} -cp '/opt/wrq/jars/*' tlc2.TLC -workers "$workers" -noGenerateSpecTE \
  -metadir /m/meta/$label "$@" -config "$cfg" "$module" > /m/out/$label.log 2>&1
code=$?
end=$(date +%s%N)
cpu1=$(awk '/usage_usec/{print $2}' /sys/fs/cgroup/cpu.stat)
echo "exit=$code wall_ms=$(( (end - start) / 1000000 )) cpu_ms=$(( (cpu1 - cpu0) / 1000 )) cpus=$(cat /sys/fs/cgroup/cpuset.cpus.effective)" >> /m/out/$label.log
grep -E 'Running|states generated, | distinct states found|depth of the complete|average outdegree|Finished in|exit=|Error|violated' /m/out/$label.log | grep -v '^Progress' 
