#!/usr/bin/env bash
# slow-tests.sh lists the tests of a nextest log that ran over the soft limit of 5 s, slowest first, once each (a
# terminated test is printed twice by nextest), and says how many ran over the hard limit of 10 s; a log with none says so.
set -euo pipefail
cd "$(dirname "$0")/../.."
script="$PWD/just/scripts/slow-tests.sh"
mkdir -p tmp
work=$(mktemp -d ./tmp/slow-tests-test.XXXXXX)
trap 'rm -rf "$work"' EXIT
esc=$(printf '\033')
cat >"$work/slow.log" <<EOL
        ${esc}[32mPASS${esc}[0m [   0.004s] (   1/6) wrq-core quick_one
        SLOW [>  5.000s] (─────────) wrq-cli::pool slow_one
        PASS [   5.000s] (   2/6) wrq-core exactly_at_the_limit
        PASS [   5.730s] (   3/6) wrq-cli::version just_over
        TIMEOUT [  10.002s] (   4/6) wrq-cli::client terminated_one
        PASS [ 149.010s] (   5/6) wrq-runner::docker_acceptance very_slow
        FAIL [   7.100s] (   6/6) wrq-coordinator slow_and_failed
────────────
     Summary [ 160.000s] 6 tests run: 4 passed (2 slow), 1 failed, 1 timed out
     TIMEOUT [  10.002s] (   4/6) wrq-cli::client terminated_one
EOL
bash "$script" "$work/slow.log" >"$work/out"
diff -u - "$work/out" <<'EOL'
Slow tests (over 5 s soft limit, 10 s hard limit): 4 over 5 s, 2 over 10 s
 149.010 s  PASS     wrq-runner::docker_acceptance very_slow
  10.002 s  TIMEOUT  wrq-cli::client terminated_one
   7.100 s  FAIL     wrq-coordinator slow_and_failed
   5.730 s  PASS     wrq-cli::version just_over
EOL
printf '        PASS [   0.004s] (   1/1) wrq-core quick_one\n' >"$work/quick.log"
bash "$script" "$work/quick.log" | diff -u - <(echo 'Slow tests (over 5 s soft limit, 10 s hard limit): none')
echo 'slow-tests-test: slow and terminated tests listed once, slowest first; a quick log says none'
