#!/usr/bin/env bash
set -euo pipefail
mkdir -p tmp
work=$(mktemp -d ./tmp/dev-test.XXXXXX)
pid=
cleanup() {
    if [ -n "$pid" ]; then kill -TERM -- "-$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
    rm -rf "$work"
}
trap cleanup EXIT
mkdir -p "$work/bin"
ln -s "$PWD/just/tests/dev-test-docker.sh" "$work/bin/docker"
export PATH="$work/bin:$PATH" WRQ_DEV_TEST_ROOT="$work"
if output=$(just shots 2>&1); then
    printf '%s\n' 'shots unexpectedly succeeded' >&2
    exit 1
fi
printf '%s\n' "$output" | grep -F 'browser container could not start'
test ! -e "$work/server-running"
test -e "$work/server-removed"
rm -f "$work/ready" "$work/server-removed"
if output=$(WRQ_DEV_TEST_NO_READY=1 timeout 25s just shots 2>&1); then
    printf '%s\n' 'shots unexpectedly accepted missing ready line' >&2
    exit 1
fi
printf '%s\n' "$output" | grep -F 'fixture server could not start'
printf '%s\n' "$output" | grep -F 'state_sizes jobs=1'
printf '%s\n' "$output" | grep -F 'saves=2'
test ! -e "$work/server-running"
test -e "$work/server-removed"
rm -f "$work/ready" "$work/server-removed"
mkfifo "$work/following"
exec 3<> "$work/following"
export WRQ_DEV_TEST_HOLD_LOGS=1
set -m
just dev > "$work/dev-output" 2>&1 &
pid=$!
set +m
if ! read -r -t 20 _ <&3; then
    printf '%s\n' 'preview did not start' >&2
    exit 1
fi
test "$(head -n 1 "$work/dev-output")" = 'http://127.0.0.1:34567'
kill -INT -- "-$pid"
wait "$pid" 2>/dev/null || true
pid=
test ! -e "$work/server-running"
test -e "$work/server-removed"
