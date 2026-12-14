#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
source just/scripts/ci-slot.sh
work="$(pwd)/tmp/ci-slot-test"
rm -rf "$work"
mkdir -p "$work"
cleanup() { pkill -P $$ 2>/dev/null || true; rm -rf "$work"; }
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
# Model macOS ps padding while retaining the process identity used by the harness.
mkdir -p "$work/bin"
printf '%s\n' '#!/usr/bin/env bash' '/bin/ps "$@" | awk "{print \$0 \" \"}"' >"$work/bin/ps"
chmod +x "$work/bin/ps"
export PATH="$work/bin:$PATH"
wait_file() {
    local path="$1" i
    for ((i=0; i<300; i++)); do [ ! -e "$path" ] || return 0; sleep 0.01; done
    fail "timed out waiting for $path"
}
runner() {
    local name="$1" dir="$2"
    exec bash -c 'source just/scripts/ci-slot.sh; trap "slot_release \"$1\"" EXIT; slot_acquire "$1" 1; printf "%s\n" "$2" >>"$3/order"; touch "$3/$2-acquired"; while [ ! -e "$3/$2-release" ]; do sleep .02; done' _ "$dir" "$name" "$work" >"$work/$name.log" 2>&1
}

mkdir -p "$work/fifo"
runner first "$work/fifo" & first=$!
wait_file "$work/first-acquired"
runner second "$work/fifo" & second=$!
for ((i=0; i<300; i++)); do [ "$(find "$work/fifo/queue" -type f | wc -l)" -ge 1 ] && break; sleep .01; done
runner third "$work/fifo" & third=$!
for ((i=0; i<300; i++)); do [ "$(find "$work/fifo/queue" -type f | wc -l)" -ge 2 ] && break; sleep .01; done
touch "$work/first-release"
wait_file "$work/second-acquired"
[ "$(cat "$work/order")" = $'first\nsecond' ] || fail 'waiters were not admitted FIFO'
touch "$work/second-release"
wait_file "$work/third-acquired"
[ "$(cat "$work/order")" = $'first\nsecond\nthird' ] || fail 'later waiter acquired out of order'
touch "$work/third-release"
wait "$first" "$second" "$third"
echo 'ci-slot-test: FIFO order passed'

mkdir -p "$work/killed"
runner holder "$work/killed" & holder=$!
wait_file "$work/holder-acquired"
runner doomed "$work/killed" & doomed=$!
for ((i=0; i<300; i++)); do [ "$(find "$work/killed/queue" -type f | wc -l)" -ge 1 ] && break; sleep .01; done
kill -KILL "$doomed"; wait "$doomed" 2>/dev/null || true
runner next "$work/killed" & next=$!
for ((i=0; i<300; i++)); do [ "$(find "$work/killed/queue" -type f | wc -l)" -ge 2 ] && break; sleep .01; done
touch "$work/holder-release"
wait_file "$work/next-acquired"
touch "$work/next-release"
wait "$holder" "$next"
echo 'ci-slot-test: killed waiter swept passed'

mkdir -p "$work/stale/queue"
printf '99999999 gone\n' >"$work/stale/queue/0000000000000000000-stale"
touch -t 200001010000 "$work/stale/queue/0000000000000000000-stale"
slot_acquire "$work/stale" 1
[ ! -e "$work/stale/queue/0000000000000000000-stale" ] || fail 'stale ticket survived sweep'
slot_release "$work/stale"
echo 'ci-slot-test: stale ticket swept passed'

mkdir -p "$work/incomplete/1"
touch -t 200001010000 "$work/incomplete/1"
slot_acquire "$work/incomplete" 1
[ -f "$work/incomplete/1/pid" ] || fail 'incomplete slot was not reclaimed'
slot_release "$work/incomplete"
echo 'ci-slot-test: incomplete slot reclaimed'

# Interrupt immediately after the directory is created, before its pid is written.
mkdir -p "$work/interrupted"
bash -c 'source just/scripts/ci-slot.sh; mkdir() { command mkdir "$@" || return; case "$*" in */1) kill -TERM "$$";; esac; }; trap "slot_release \"$1\"" EXIT; trap "exit 143" TERM; slot_acquire "$1" 1' _ "$work/interrupted" || true
[ ! -d "$work/interrupted/1" ] || fail 'TERM during acquire left a slot'
echo 'ci-slot-test: interrupted acquire released'

for signal in exit TERM INT HUP; do
    mkdir -p "$work/$signal"
    if [ "$signal" = exit ]; then
        bash -c 'source just/scripts/ci-slot.sh; trap "slot_release \"$1\"" EXIT; slot_acquire "$1" 1; exit' _ "$work/$signal"
    else
        set -m
        bash -c 'source just/scripts/ci-slot.sh; trap "slot_release \"$1\"" EXIT; trap "exit 130" INT; trap "exit 143" TERM; trap "exit 129" HUP; slot_acquire "$1" 1; while :; do sleep .1; done' _ "$work/$signal" & pid=$!
        set +m
        for ((i=0; i<300; i++)); do [ -d "$work/$signal/1" ] && break; sleep .01; done
        kill -s "$signal" "$pid"; wait "$pid" 2>/dev/null || true
    fi
    [ -z "$(find "$work/$signal/queue" -type f -print -quit)" ] || fail "$signal left a ticket"
    [ ! -d "$work/$signal/1" ] || fail "$signal left a slot"
done
echo 'ci-slot-test: exit TERM INT HUP release passed'
