#!/usr/bin/env bash
# `just/scripts/ci-quiet.sh <recipe> <command…>`: a public `just ci` recipe's work, whole output in `tmp/ci-<recipe>.log`, live progress and the report on the
# terminal (`just/README.md`). On the runner (`GITHUB_ACTIONS=true`) and inside another `just ci` run (`WRQ_CI_DEPTH` set) the command
# runs as it is, so main's job logs and the outer run's log keep every line.
set -uo pipefail
cd "$(dirname "$0")/../.." || exit 1
recipe="$1"
shift
if [ -n "${WRQ_CI_DEPTH:-}" ] || [ "${GITHUB_ACTIONS:-}" = true ]; then
    export WRQ_CI_DEPTH="$(( ${WRQ_CI_DEPTH:-0} + 1 ))"
    exec "$@"
fi
export WRQ_CI_DEPTH=1
mkdir -p tmp
log="tmp/ci-$recipe.log"
# The command runs apart, so that a TERM, INT or HUP (a `timeout`, Ctrl-C) reaches this script at once: it passes the signal on, waits
# for the command to end and still prints the report, with the steps that ended and the log's name. Job control (`set -m`) gives it its
# own process group and leaves INT unignored, which a non-interactive shell's `&` would not; its stdin is closed, as no recipe reads one.
signalled=0
command_pid=
# The signal goes to the command's whole process group (the command is its leader), as a terminal sends Ctrl-C to everything it started.
forward() { [ -z "$command_pid" ] || kill -s "$1" -- "-$command_pid" 2>/dev/null || kill -s "$1" "$command_pid" 2>/dev/null; }
trap 'signalled=143; forward TERM' TERM
trap 'signalled=130; forward INT' INT
trap 'signalled=129; forward HUP' HUP
# The documented log name is fixed. Serialize the same recipe in one checkout so
# two invocations cannot truncate or interleave each other's complete output.
lock="tmp/.ci-$recipe-log-lock"
held=0
shown=0
trap '[ "$held" -eq 0 ] || rm -rf "$lock"' EXIT
while ! mkdir "$lock" 2>/dev/null; do
    if [ -f "$lock/pid" ] && ! kill -0 "$(cat "$lock/pid" 2>/dev/null)" 2>/dev/null; then rm -rf "$lock"; fi
    if [ -d "$lock" ] && [ ! -f "$lock/pid" ] && [ -n "$(find "$lock" -maxdepth 0 -mmin +1)" ]; then rm -rf "$lock"; fi
    if [ "$signalled" -ne 0 ]; then
        echo "$recipe: FAILED (exit $signalled) in ${SECONDS}s, log $log"
        exit "$signalled"
    fi
    sleep 1
    if [ "$shown" -eq 0 ]; then echo "$recipe: running, log $log" >&2; shown=1; fi
done
held=1
echo $$ >"$lock/pid"
: >"$log"
# A read from the terminal by a command outside the foreground group would stop it with no output: it fails instead, in the log.
trap '' TTIN TTOU
set -m
"$@" >>"$log" 2>&1 </dev/null &
command_pid=$!
set +m
# A signal that came before the command had a process to receive it.
case "$signalled" in 143) forward TERM ;; 130) forward INT ;; 129) forward HUP ;; esac
# A short run prints only its final report.
progress() {
    local sleep_pid= waiting= line=
    trap '[ -z "$sleep_pid" ] || kill "$sleep_pid" 2>/dev/null; exit' TERM
    while kill -0 "$command_pid" 2>/dev/null; do
        sleep 1 &
        sleep_pid=$!
        wait "$sleep_pid" || return
        if [ "$shown" -eq 0 ] && kill -0 "$command_pid" 2>/dev/null; then echo "$recipe: running, log $log" >&2; shown=1; fi
        if [ -z "$waiting" ]; then
            line="$(grep -m 1 '^waiting for CI slot: position ' "$log" || true)"
            if [ -n "$line" ]; then echo "$line" >&2; waiting=1; fi
        fi
    done
}
progress &
progress_pid=$!
status=0
wait "$command_pid" || status=$?
while kill -0 "$command_pid" 2>/dev/null; do wait "$command_pid" || status=$?; done
duration="$SECONDS"
kill "$progress_pid" 2>/dev/null || true
wait "$progress_pid" 2>/dev/null || true
[ "$signalled" -eq 0 ] || status="$signalled"
just/scripts/ci-report.sh "$recipe" "$log" "$status" "$duration"
exit "$status"
