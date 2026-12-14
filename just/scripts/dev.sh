#!/usr/bin/env bash
set -euo pipefail
mode=${1:?expected dev or shots}
mkdir -p tmp
work=$(mktemp -d ./tmp/wrq-preview.XXXXXX)
server="wrq-preview-server-$$"
browser="wrq-preview-browser-$$"
log_pid=
docker_local() { docker --context default "$@"; }
created="$(date -u +%s)000"
run="wrq-preview-$$-$created"
# Remove an object of ours by name only when its inspected labels carry this run's `wrq.dev.run`.
remove_own() {
    local label
    label="$(docker_local "$1" inspect --format '{{index .Config.Labels "wrq.dev.run"}}' "$2" 2>/dev/null)" || return 0
    [ "$label" = "$run" ] || return 0
    if [ "$1" = image ]; then docker_local image rm -f "$2"; else docker_local rm -f "$2"; fi >/dev/null 2>&1 || true
}
cleanup() {
    trap '' INT TERM HUP
    if [ -n "$log_pid" ]; then kill "$log_pid" 2>/dev/null || true; wait "$log_pid" 2>/dev/null || true; fi
    for name in "$browser" "$server"; do
        remove_own container "$name"
        remove_own image "$name"
    done
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP
if ! docker_local build --target server --label wrq.managed=true --label wrq.component=test --label "wrq.created=$created" --label "wrq.dev.run=$run" -t "$server" -f just/docker/dev.Dockerfile . > "$work/build.log" 2>&1; then
    cat "$work/build.log" >&2
    exit 1
fi
if [ "$mode" = shots ]; then
    if ! docker_local build --target browser --label wrq.managed=true --label wrq.component=test --label "wrq.created=$created" --label "wrq.dev.run=$run" -t "$browser" -f just/docker/dev.Dockerfile . > "$work/build.log" 2>&1; then
        cat "$work/build.log" >&2
        exit 1
    fi
fi
docker_local run -d --name "$server" --label wrq.managed=true --label wrq.component=test --label "wrq.created=$created" --label "wrq.dev.run=$run" -p 127.0.0.1::8080 "$server" >/dev/null
mkfifo "$work/ready"
docker --context default logs -f "$server" > "$work/ready" 2>&1 &
log_pid=$!
deadline=$((SECONDS + 20))
exec 3< "$work/ready"
ready=
while (( SECONDS < deadline )) && IFS= read -r -t "$((deadline - SECONDS))" line <&3; do
    if [ "$line" = '0.0.0.0:8080' ]; then ready=1; break; fi
    printf '%s\n' "$line" >> "$work/startup.log"
done
exec 3<&-
if [ -z "$ready" ]; then
    printf '%s\n' 'fixture server could not start' >&2
    if [ -f "$work/startup.log" ]; then tail -n 40 "$work/startup.log" >&2; fi
    exit 1
fi
kill "$log_pid" 2>/dev/null || true
wait "$log_pid" 2>/dev/null || true
log_pid=
address=$(docker_local port "$server" 8080/tcp)
if [ "$mode" = dev ]; then
    printf 'http://%s\n' "$address"
    docker --context default logs -f "$server" >&2 &
    log_pid=$!
    wait "$log_pid"
    log_pid=
else
    if ! docker_local run -d --name "$browser" --label wrq.managed=true --label wrq.component=test --label "wrq.created=$created" --label "wrq.dev.run=$run" --network "container:$server" "$browser" >/dev/null; then
        printf '%s\n' 'browser container could not start' >&2
        exit 1
    fi
    shots_status=0
    if [ "${WRQ_SHOTS_FIXED:-0}" = 1 ]; then
        docker_local cp just/lib/shots-fixed.js "$browser:/app/shots-fixed.js"
        docker_local exec "$browser" node /app/shots-fixed.js > "$work/list"
    else
        docker_local exec -e "WRQ_SHOTS_PHONE=${WRQ_SHOTS_PHONE:-0}" "$browser" node /app/shots.js > "$work/list" || shots_status=$?
    fi
    mkdir -p tmp/shots
    docker_local cp "$browser:/shots/." tmp/shots/
    while IFS= read -r file; do printf 'tmp/shots/%s\n' "$file"; done < "$work/list"
    exit "$shots_status"
fi
