#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
just --dry-run install 2>&1 | grep -Fx 'WRQ_BUILD_ID="$(git rev-parse --short HEAD)" cargo install --path crates/wrq-cli --locked --force'
mkdir -p tmp
testdir=$(mktemp -d "$PWD/tmp/runner-test-XXXXXX")
trap 'rm -rf "$testdir"' EXIT
cat > "$testdir/docker" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$RUNNER_TEST_LOG"
# After a build the image exists and says what it was built from; before it, it does not.
case "$*" in *' build '*) : > "$RUNNER_TEST_LOG.built";; esac
case "$*" in *'image inspect --format {{json'*) printf '%s\n' "${RUNNER_TEST_IMAGE_LABELS:-{\}}"; exit 0;; esac
case "$*" in *'image inspect --format'*) printf 'abc123 2026-11-18T10:00:00Z 7\n'; exit 0;; esac
case "$*" in *'info --format'*) printf 'x86_64\n'; exit 0;; esac
case "$*" in *'volume inspect'*) exit 1;; esac
case "$*" in *'image inspect'*) [ -e "$RUNNER_TEST_LOG.built" ] || exit 1;; esac
# status: the running container's image and unit label, and the unit file the probe container reads.
case "$*" in *'{{.Config.Image}}'*) [ -n "${RUNNER_TEST_CONTAINER:-}" ] || exit 1; printf '%s\n' "$RUNNER_TEST_CONTAINER"; exit 0;; esac
case "$*" in *'--entrypoint cat'*) [ -e "$RUNNER_TEST_LOG.unit" ] || exit 1; cat "$RUNNER_TEST_LOG.unit"; exit 0;; esac
# down reads the runner label, the id and the unit label; up reads the unit label alone.
case "$*" in *' inspect --format {{ index'*) printf '%s fake-runner-id %s\n' "$WRQ_RUNNER_CONTAINER" "${RUNNER_TEST_UNIT:-}"; exit 0;; esac
case "$*" in *' inspect --format {{index'*) printf '%s\n' "${RUNNER_TEST_UNIT:-}"; exit 0;; esac
case "$*" in *' inspect wrq-runner-test'*) [ "${RUNNER_EXISTS:-0}" = 1 ] || exit 1;; esac
case "$*" in *':/units '*) cat > "$RUNNER_TEST_LOG.unit"; exit 0;; esac
case "$*" in *' build '*' -f docker/runner.Dockerfile -') cat > "$RUNNER_TEST_LOG.context";; esac
# Deploy probes the local coordinator, PID 1's executable, and the active host config.
case "$*" in *'exec -i '*'wrq vm deploy-hold')
    read -r request
    jq -ec '{since:"1970-01-01T00:00:00.001Z",reason:.reason} | {code:0,queue_hold:.}' <<< "$request" | tee "$RUNNER_TEST_LOG.hold"
    jq -e --argjson limit "${FAKE_HOLD_LIMIT:-30}" '.hold_limit_minutes == $limit' <<< "$request" >/dev/null; exit $?;;
    *'exec -i '*'wrq vm deploy-release')
    rm -f "$RUNNER_TEST_LOG.hold"; echo '{"code":0}'; exit 0;;
    *'exec -i '*'wrq vm reload-version'|*'exec -i '*'wrq vm deploy-reload')
    read -r request
    if jq -e '.verb == "deploy-reload" and .id == null' <<< "$request" >/dev/null; then
        if [ -n "${FAKE_DRAIN:-}" ] && [ ! -e "$RUNNER_TEST_LOG.drained" ]; then
            touch "$RUNNER_TEST_LOG.drained"
            echo '{"code":0,"progress":"waiting"}'
        elif [ "${FAKE_DRAIN:-}" = expire ]; then
            rm -f "$RUNNER_TEST_LOG.hold"
            echo '{"code":64,"error":"queue hold expired after 1m; queue released"}'
        else
            echo '{"code":0,"progress":""}'
        fi
        exit 0
    fi
    if [ "$FAKE_MODE" = unsupported ]; then
        printf '%s\n' '{"code":64,"error":"unknown vm verb reload-version"}'
        exit 0
    fi
    if jq -e '.verb == "reload-version" and .id == null and .version == 4 and .after == 0' <<< "$request" >/dev/null; then
        printf '%s\n' '{"code":64,"error":"reload-version requires a target"}'
        exit 0
    fi
    jq -e --arg target "$(<"$RUNNER_TEST_LOG.version")" '.verb == (if .reason == null then "reload-version" else "deploy-reload" end) and .id == $target and .version == 4 and .after == 0' <<< "$request" >/dev/null || exit 1
    candidate="$RUNNER_TEST_LOG.volume/versions/$(<"$RUNNER_TEST_LOG.version")"
    reason=$(jq -r '.reason // empty' <<< "$request")
    if [[ $FAKE_MODE = old_publication || ${FAKE_DRAIN:-} = publication_fallback ]] && [ -e "$candidate/failed" ]; then
        printf '{"code":64,"error":"version %s is refused: reload would select no newer version instead"}\n' "${candidate##*/}"
        exit 0
    fi
    if [ -n "$reason" ]; then
        grep -Fx "deploy pending: $reason" "$candidate/failed" >/dev/null || exit 1
        if [ "${FAKE_DRAIN:-}" = late-expiry ]; then
            rm -f "$RUNNER_TEST_LOG.hold"
            echo '{"code":64,"error":"queue hold expired after 1m; queue released"}'
            exit 0
        fi
    fi
    rc=0; reply=$(wrq reload 2>&1) || rc=$?
    if [ "$rc" = 0 ] || [ "$FAKE_MODE" = cut ]; then rm -f "$candidate/failed"; fi
    if [ "$rc" = 69 ]; then exit 1; fi
    jq -nc --argjson code "$rc" --arg message "$reply" \
        '{code:$code, error:(if $code != 0 then $message else null end)}'; exit 0;;
    *'exec -i '*'wrq vm ls')
    # The old listing cannot finish within the guard's deadline on a large ledger.
    exec node -e '
        process.stdout.write("{\"code\":0,\"jobs\":[" + "{\"phase\":\"Ended\"},".repeat(3_000_000));
        setTimeout(() => { console.log("{\"phase\":\"Ended\"}]}"); }, 16000);
    ';;
    *'exec -i '*'wrq vm ls-active')
    read -r request
    jq -e '.verb == "ls-active" and .worktree == null and .version == 4' <<< "$request" >/dev/null || exit 1
    case ${FAKE_LIST:-} in
        slow) exec sleep 4;;
        unsupported) echo '{"code":64,"error":"unknown vm verb ls-active"}'; exit 0;;
    esac
    if [ -n "${FAKE_JOBS:-}" ]; then printf '%s\n' "$FAKE_JOBS"; else echo '{"code":0,"jobs":[]}'; fi
    exit 0;;
    *'exec -i '*'wrq vm version'*)
    read -r request
    jq -e '.verb == "version" and .version == 4 and .after == 0' <<< "$request" >/dev/null || exit 1
    current=0.1.0-${FIXTURE_COMMIT:0:7}; recovering=null; checked=null; progress=
    case $FAKE_MODE in
        old_publication) current=0.1.0-${OLD_COMMIT:0:7}-20261205T202007Z;;
        unknown_publication) current=0.1.0-0000000;;
    esac
    if [ "${FAKE_DRAIN:-}" = publication_fallback ] && [ -e "$RUNNER_TEST_LOG.drained" ]; then
        current=0.1.0-${OLD_COMMIT:0:7}-20261205T202007Z
    fi
    if [ -f "$RUNNER_TEST_LOG.reload" ]; then
        case $FAKE_MODE in
            unreachable|lost) exit 1;;
            ok|cut|retry_reply|progressing)
                current=$(<"$RUNNER_TEST_LOG.version")
                if [ "$FAKE_MODE" = progressing ]; then recovering=3; checked=1; else progress='service up, since 1970-01-01T00:00:00.001Z'; fi;;
            reported) if [ -e "$RUNNER_TEST_LOG.switch-refused" ]; then current=$(<"$RUNNER_TEST_LOG.version"); fi;;
        esac
    fi
    case ${FAKE_CAPABILITY:-true} in
        unreadable) echo invalid; exit 0;;
        absent) capability=null;;
        false) capability=false;;
        *) capability=true;;
    esac
    jq -nc --arg v "$current" --arg progress "$progress" --argjson h "$capability" --argjson r "$recovering" --argjson c "$checked" \
        '{code:0, runner_version:$v, runner_client_path:"/usr/local/bin/wrq", progress:$progress, recovering:$r, recovery_checked:$c} +
         (if $h == null then {} else {handover:$h} end)'; exit 0;; esac
case "$*" in *'exec '*' /proc/1/exe version --check')
    case ${FAKE_CAPABILITY:-true} in
        launcher-unreadable) exit 1;;
        launcher-legacy) echo '{}';;
        *) echo '{"handover":true}';;
    esac; exit 0;;
    *'exec '*' /usr/local/bin/wrq version --check')
        printf '{"ledger_schema":%s}\n' "${FAKE_SCHEMA:-2}"; exit 0;;
    *'exec '*' cat /proc/loadavg') printf '%s 0.00 0.00 1/1 1\n' "${FAKE_LOAD:-3}"; exit 0;;
    *'exec '*' cat /etc/wrq/host.toml')
        if [ -n "${FAKE_LIMIT:-}" ]; then printf 'deploy_max_load = %s\n' "$FAKE_LIMIT"; fi; exit 0;;
    *'--entrypoint wrq '*' version --check') echo '{"ledger_schema":2}'; exit 0;;
    *' startup-evidence '*)
        if [[ $* = *' exec '* ]] && [ "${FAKE_MODE:-}" = fallback ]; then exit 1; fi
        if [ ! -e "$RUNNER_TEST_LOG.reload" ]; then echo '{}'; exit 0; fi
        version=${@: -2:1}
        scope=${@: -1}
        root=$RUNNER_TEST_LOG.volume
        proc=$root/proc
        mkdir -p "$proc/1" "$proc/42"
        printf 'WRQ_READY_SECS=%s\0' "${FAKE_STALL:-120}" > "$proc/1/environ"
        printf 'WRQ_STARTUP_TOKEN=live\0' > "$proc/42/environ"
        ln -sf "$root/versions/$version/wrq" "$proc/42/exe"
        case ${FAKE_MODE:-} in
            progressing) step=reconcile
                count=1
                if [ -f "$RUNNER_TEST_LOG.sample" ]; then count=2; fi
                : > "$RUNNER_TEST_LOG.sample";;
            stale|static) step=reconcile; count=1
                if [ "$FAKE_MODE" = stale ]; then rm -f "$proc/42/exe"; fi;;
            ok|cut|retry_reply) step='service up'; count=null;;
            fallback) printf 'no startup step progressed\n' > "$RUNNER_TEST_LOG.volume/versions/$version/failed"; step=; count=null;;
            *) step=; count=null;;
        esac
        export FAKE_STARTUP_REPORT=
        if [ -n "$step" ]; then
            FAKE_STARTUP_REPORT=$(printf '{"version":"%s","step":"%s","count":%s,"since":"1970-01-01T00:00:00.001Z","pid":42,"token":"live"}\n' "$version" "$step" "$count")
        fi
        script=${@: -4:1}
        script=${script//\/usr\/local\/bin\/wrqd --startup-evidence/echo \"\$FAKE_STARTUP_REPORT\"}
        script=${script//\/var\/lib\/wrq/$root}
        sh -c "${script//\/proc\//$proc/}" startup-evidence "$version" "$scope"; exit $?;;
esac
# Execute the deploy script with a fake volume and the built binary's version output.
case "$*" in *'--entrypoint sh'*' -s '*)
    cat > "$RUNNER_TEST_LOG.copy"
    mkdir -p "$RUNNER_TEST_LOG.image/ui" "$RUNNER_TEST_LOG.volume"
    printf '%s\n' '#!/usr/bin/env bash' 'if [ "${2:-}" = --check ]; then' \
        '    echo '\''{"protocol":5,"ledger_schema":2}'\''' \
        'elif [ "$*" = "version --long" ]; then echo "wrq 0.1.0-${FIXTURE_COMMIT:0:7} (protocol 5)"; else exit 2; fi' > "$RUNNER_TEST_LOG.image/wrq"
    chmod +x "$RUNNER_TEST_LOG.image/wrq"
    awk -v vol="$RUNNER_TEST_LOG.volume" -v img="$RUNNER_TEST_LOG.image" '
        { gsub("/var/lib/wrq",vol); gsub("/usr/local/(bin|share/wrq)",img); print }' "$RUNNER_TEST_LOG.copy" |
        PATH="$RUNNER_TEST_LOG.image:$PATH" sh -s "${@: -2}" "${@: -1}" | tee "$RUNNER_TEST_LOG.version"
    copy_status=${PIPESTATUS[1]}
    # The volume write completed, but the deploy client never got the reply.
    if [ "${FAKE_MODE:-}" = interrupted ]; then exit 137; fi
    exit "$copy_status";; esac
case "$*" in *' exec '*'/proc/'*)
    version=$(cat "$RUNNER_TEST_LOG.version")
    [ ! -d "$RUNNER_TEST_LOG.volume/versions/$version" ] || { printf 'concurrent switch found version during inspection\n' >&2; exit 1; }
    [ -d "$RUNNER_TEST_LOG.volume/discarding-$version" ] || { printf 'held version is not outside versions\n' >&2; exit 1; }
    : > "$RUNNER_TEST_LOG.switch-refused"
    case ${FAKE_MODE:-} in executable|restore_failed) printf '/var/lib/wrq/discarding-%s/wrq\n' "$version";; inspect_failed) exit 1;; *) printf '/usr/local/bin/wrq\n';; esac; exit 0;; esac
case "$*" in *'--entrypoint mv '*)
    from=${@: -2:1}; to=${@: -1}; from=${from#/var/lib/wrq/}; to=${to#/var/lib/wrq/}
    if [ "${FAKE_MODE:-}" = restore_failed ] && [[ $from = discarding-* ]]; then exit 1; fi
    [ ! -e "$RUNNER_TEST_LOG.volume/$to" ] || exit 1
    mv "$RUNNER_TEST_LOG.volume/$from" "$RUNNER_TEST_LOG.volume/$to"; exit $?;; esac
case "$*" in *'--entrypoint rm '*) target=${@: -1}; rm -rf "$RUNNER_TEST_LOG.volume/${target#/var/lib/wrq/}"; exit 0;; esac
case "$*" in *' run --rm -i '*) cat >/dev/null;; esac
EOF
export FIXTURE_COMMIT=1234567890abcdef1234567890abcdef12345678
export OLD_COMMIT=9e1a813903183886e169ae86e4d97abb35a775b6
cat > "$testdir/git" <<'EOF'
#!/usr/bin/env bash
case "$*" in
    'rev-parse HEAD') echo "$FIXTURE_COMMIT";;
    "merge-base --is-ancestor f2fed2b21ae94bcba412706a6aa0cf439a9c8117 ${FIXTURE_COMMIT:0:7}^{commit}"|\
    "merge-base --is-ancestor ${OLD_COMMIT:0:7}^{commit} f2fed2b21ae94bcba412706a6aa0cf439a9c8117") exit 0;;
    'merge-base --is-ancestor '*) exit 1;;
    "archive $FIXTURE_COMMIT") echo 'committed build context';;
    "show $FIXTURE_COMMIT:just/deps/runner-rust-image") echo 'rust:committed';;
    "show $FIXTURE_COMMIT:just/deps/runner-docker-image") echo 'docker:committed';;
    "show $FIXTURE_COMMIT:just/deps/runner-runtime-image") echo 'runtime:committed';;
    "show $FIXTURE_COMMIT:Cargo.toml") printf '[workspace.package]\nversion = "0.1.0"\n';;
    *) exit 1;;
esac
EOF
# A read of a working-tree pin sees a dirty value, not the committed fixture above.
cat > "$testdir/cat" <<'EOF'
#!/bin/sh
case "$*" in
    just/deps/runner-rust-image) echo 'rust:dirty';;
    just/deps/runner-docker-image) echo 'docker:dirty';;
    just/deps/runner-runtime-image) echo 'runtime:dirty';;
    *) exec /bin/cat "$@";;
esac
EOF
chmod +x "$testdir/docker" "$testdir/git" "$testdir/cat"
export PATH="$testdir:$PATH" RUNNER_TEST_LOG="$testdir/log"
export WRQ_RUNNER_CONTAINER=wrq-runner-test WRQ_RUNNER_IMAGE=localhost/wrq-runner:test WRQ_RUNNER_UNIT_DIR=/units-test
export WRQ_IMAGE_VERSION=0.1.0-1795514291
if RUNNER_EXISTS=1 just runner-up; then
    printf 'startup accepted an existing container\n' >&2; exit 1
fi
if grep -F 'volume create' "$RUNNER_TEST_LOG"; then
    printf 'startup touched volumes before refusing an existing container\n' >&2; exit 1
fi
the_quadlet_gets_the_scratch_volume_only_when_configured() {
    just runner-up
    if grep -F '/srv/ci/scratch' "$RUNNER_TEST_LOG.unit"; then
        printf 'unconfigured scratch mount appeared\n' >&2; exit 1
    fi
    cp examples/mgr-host/host.toml "$testdir/host.toml"
    printf '\n[storage]\nscratch_dir = "/srv/ci/scratch"\n' >> "$testdir/host.toml"
    WRQ_RUNNER_CONFIG="$testdir/host.toml" just runner-up
    grep -Fx 'Volume="/srv/ci/scratch:/srv/ci/scratch"' "$RUNNER_TEST_LOG.unit"
}
the_quadlet_gets_the_scratch_volume_only_when_configured
if grep -E -- '--network|traefik' "$RUNNER_TEST_LOG"; then
    printf 'startup published the page without WRQ_RUNNER_HOST_NAME\n' >&2; exit 1
fi
grep -Fx -- 'Label="wrq.runner=wrq-runner-test"' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'Environment=DOCKER_BUILDKIT=0' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'Environment=COMPOSE_BAKE=false' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'Volume=/sys/fs/cgroup:/host-cgroup:ro' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'Environment=WRQ_CGROUP_ROOT=/host-cgroup' "$RUNNER_TEST_LOG.unit"
# The unit, not a docker run, starts the runner, and it restarts with the host.
if grep -F -- 'run -d' "$RUNNER_TEST_LOG"; then
    printf 'startup ran the container itself\n' >&2; exit 1
fi
grep -Fx -- 'Restart=always' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'RestartSec=5' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'ExecStartPre=/usr/bin/mkdir -m 700 -p "/dev/shm/wrq"' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'Volume="/dev/shm/wrq:/run/wrq-job-logs"' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'StartLimitIntervalSec=0' "$RUNNER_TEST_LOG.unit"
if grep -F -- '-network.service' "$RUNNER_TEST_LOG.unit"; then printf 'unit ordered after a network it does not join\n' >&2; exit 1; fi
grep -Fx -- 'WantedBy=default.target' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'Image=localhost/wrq-runner:test' "$RUNNER_TEST_LOG.unit"
cp examples/mgr-host/host.toml "$testdir/logs.toml"
printf '\n[logs]\ndir = "/run/job tmpfs/wrq"\n' >> "$testdir/logs.toml"
WRQ_RUNNER_CONFIG="$testdir/logs.toml" just runner-up
grep -Fx 'Volume="/run/job tmpfs/wrq:/run/wrq-job-logs"' "$RUNNER_TEST_LOG.unit"
grep -Fx 'Environment="WRQ_JOB_LOG_HOST_DIR=/run/job tmpfs/wrq"' "$RUNNER_TEST_LOG.unit"
# A runner the unit already started is rewritten in place (an upgrade); one started by hand is refused above.
RUNNER_EXISTS=1 RUNNER_TEST_UNIT=wrq-runner-test.service WRQ_CI_SOCKET=/run/podman-test.sock \
    just runner-up > "$testdir/runner-up.out"
grep -Fx 'runner: for an existing unit, run WRQ_RUNNER_CONTAINER=wrq-runner-test WRQ_CI_SOCKET=/run/podman-test.sock just runner-restart' "$testdir/runner-up.out"
# Status: the unit file is written, but nothing runs it yet, then the unit started the container, then a hand-started one.
if just runner-status; then printf 'status said yes with no container\n' >&2; exit 1; fi
RUNNER_TEST_CONTAINER="localhost/wrq-runner:test wrq-runner-test.service" just runner-status | grep -F 'would start after a host restart: yes'
if RUNNER_TEST_CONTAINER="localhost/wrq-runner:test " just runner-status | grep -F 'would start after a host restart: yes'; then
    printf 'status said yes for a container docker run started\n' >&2; exit 1
fi
mv "$RUNNER_TEST_LOG.unit" "$RUNNER_TEST_LOG.unit.kept"
if RUNNER_TEST_CONTAINER="localhost/wrq-runner:test wrq-runner-test.service" just runner-status; then
    printf 'status said yes with no unit file\n' >&2; exit 1
fi
mv "$RUNNER_TEST_LOG.unit.kept" "$RUNNER_TEST_LOG.unit"
just runner-down
grep -F -- 'stop --time -1 fake-runner-id' "$RUNNER_TEST_LOG"
# A runner the unit manages is stopped through systemd, never by docker (Restart=always would start it again).
: > "$RUNNER_TEST_LOG"
if RUNNER_TEST_UNIT=wrq-runner-test.service just runner-down; then printf 'down stopped a unit-managed runner\n' >&2; exit 1; fi
if grep -F -- 'stop --time' "$RUNNER_TEST_LOG"; then printf 'down ran docker stop\n' >&2; exit 1; fi
# With a host name the unit joins the Traefik network and carries the router labels, besides the wrq ones.
: > "$RUNNER_TEST_LOG"
WRQ_RUNNER_HOST_NAME=wrq.test.local just runner-up
run=$(cat "$RUNNER_TEST_LOG.unit")
for want in 'Network=exposed' 'Wants=exposed-network.service' 'After=exposed-network.service' 'Label="wrq.runner=wrq-runner-test"' 'Label="wrq.managed=true"' \
    'Label="traefik.enable=true"' 'Label="traefik.docker.network=exposed"' \
    'Label="traefik.http.routers.wrq.rule=Host(`wrq.test.local`)"' \
    'Label="traefik.http.routers.wrq.entrypoints=websecure"' 'Label="traefik.http.routers.wrq.tls=true"' \
    'Label="traefik.http.routers.wrq.service=wrq"' \
    'Label="traefik.http.services.wrq.loadbalancer.server.port=8080"' \
    'Label="traefik.http.routers.wrq-http.rule=Host(`wrq.test.local`)"' \
    'Label="traefik.http.routers.wrq-http.entrypoints=http"' \
    'Label="traefik.http.routers.wrq-http.middlewares=to-https@file"'; do
    grep -Fqx -- "$want" <<< "$run" || { printf 'unit lacks: %s\n%s\n' "$want" "$run" >&2; exit 1; }
done
# The network and the router name are settable, so a second runner takes neither.
: > "$RUNNER_TEST_LOG"
WRQ_RUNNER_HOST_NAME=two.test.local WRQ_RUNNER_NETWORK=other WRQ_RUNNER_ROUTER=two just runner-up
run=$(cat "$RUNNER_TEST_LOG.unit")
for want in 'Network=other' 'Label="traefik.docker.network=other"' 'Label="traefik.http.routers.two.rule=Host(`two.test.local`)"' \
    'Label="traefik.http.routers.two-http.rule=Host(`two.test.local`)"'; do
    grep -Fqx -- "$want" <<< "$run" || { printf 'unit lacks: %s\n%s\n' "$want" "$run" >&2; exit 1; }
done
# The container says what it is, in the OCI labels (taken from the image) and by host.
: > "$RUNNER_TEST_LOG"
just runner-up
run=$(cat "$RUNNER_TEST_LOG.unit")
for want in 'Label="wrq.host=job-host"' 'Label="org.opencontainers.image.title=wrq runner"' \
    'Label="org.opencontainers.image.description=wrq coordinator and runner for job-host"' \
    'Label="org.opencontainers.image.source=https://github.com/martynovs/wrq"' \
    'Label="org.opencontainers.image.revision=abc123"' 'Label="org.opencontainers.image.version=7"' \
    'Label="org.opencontainers.image.created=2026-11-18T10:00:00Z"' 'Exec=serve --config /etc/wrq/host.toml --host job-host'; do
    grep -Fqx -- "$want" <<< "$run" || { printf 'unit lacks: %s\n%s\n' "$want" "$run" >&2; exit 1; }
done
case $run in *rust-lang*) printf 'run carries a rust-lang label\n' >&2; exit 1;; esac
# The host name is settable, and the image build carries the same labels.
: > "$RUNNER_TEST_LOG"
WRQ_RUNNER_HOST=two just runner-up
grep -Fx -- 'Label="wrq.host=two"' "$RUNNER_TEST_LOG.unit"
grep -Fx -- 'Exec=serve --config /etc/wrq/host.toml --host two' "$RUNNER_TEST_LOG.unit"
rm -f "$RUNNER_TEST_LOG.built"
: > "$RUNNER_TEST_LOG"
just runner-image 7
build=$(grep -F -- ' build ' "$RUNNER_TEST_LOG")
for want in '--label wrq.host=job-host' '--label org.opencontainers.image.description=wrq coordinator and runner for job-host' \
    "--label org.opencontainers.image.revision=$FIXTURE_COMMIT" "--build-arg WRQ_BUILD_COMMIT=$FIXTURE_COMMIT" '--label org.opencontainers.image.version=7' \
    '--label wrq.pin=7' '--build-arg RUST_IMAGE=rust:committed' '--build-arg DOCKER_IMAGE=docker:committed'; do
    case $build in *"$want"*) ;; *) printf 'build lacks: %s\n%s\n' "$want" "$build" >&2; exit 1;; esac
done
case $build in *'org.opencontainers.image.created=20'*) ;; *) printf 'build lacks a creation time\n' >&2; exit 1;; esac
grep -Fx 'committed build context' "$RUNNER_TEST_LOG.context"
# An image that still carries the Rust base image's label is refused.
rm -f "$RUNNER_TEST_LOG.built"
if RUNNER_TEST_IMAGE_LABELS='{"org.opencontainers.image.source":"https://github.com/rust-lang/docker-rust"}' just runner-image 7; then
    printf 'a runner image with a rust-lang label was accepted\n' >&2; exit 1
fi
# runner-deploy, with a fake wrq client and the fake docker. The script places a version, reloads, and waits for the
# runner to answer as that version and to be done recovering. A refused or unswitched version is taken out of the
# volume again; a reload that was lost is not (it may have started the switch); a runner that never answers as the
# version is a failure that says so.
cat > "$testdir/wrq" <<'EOF'
#!/usr/bin/env bash
case "$*" in
    version) echo "wrq 0.1.0 (protocol 4, build unknown build (reinstall with just install))";;
    reload)
        : > "$RUNNER_TEST_LOG.reload"
        case "$FAKE_MODE" in
            slow_refusal) sleep 5.2; echo "wrq: version $(cat "$RUNNER_TEST_LOG.version") is refused (candidate check timed out)" >&2; exit 64;;
            missing_manifest)
                full=$(<"$RUNNER_TEST_LOG.version")
                printf 'wrq: version %s is refused (cannot read /var/lib/wrq/versions/%s/manifest.toml)\n' "$full" "$full" >&2; exit 64;;
            refused|executable|reported|inspect_failed|restore_failed) echo "wrq: version $(cat "$RUNNER_TEST_LOG.version") is refused (protocol)" >&2; exit 64;;
            cut) echo "wrq: lost the coordinator, reconnecting" >&2; exit 69;;
            lost|unreachable) echo "wrq: gave up waiting" >&2; exit 69;;
            noswitch|retry_reply) echo "host config reloaded";;
            ambiguous) echo "wrq: host config refused" >&2; exit 64;;
            *) echo "host config reloaded; switching to version $(cat "$RUNNER_TEST_LOG.version")";;
        esac;;
esac
EOF
chmod +x "$testdir/wrq"
export WRQ_BIN="$testdir/wrq" WRQ_DEPLOY_POLL_SECS=0.1 WRQ_RECONNECT_SECS=2 WRQ_DEPLOY_REFUSAL_WAIT=1
deploy() {
    rm -f "$RUNNER_TEST_LOG.built" "$RUNNER_TEST_LOG.version" "$RUNNER_TEST_LOG.switch-refused" "$RUNNER_TEST_LOG.reload" "$RUNNER_TEST_LOG.sample"
    rm -f "$RUNNER_TEST_LOG.drained" "$RUNNER_TEST_LOG.hold"
    rm -rf "$RUNNER_TEST_LOG.volume"
    : > "$RUNNER_TEST_LOG"
    local mode=$1; shift
    FAKE_MODE=$mode just runner-deploy "$@"
}
for mode in old_publication unknown_publication; do
    if deploy "$mode" >"$testdir/$mode.out" 2>&1; then
        printf 'deploy accepted %s\n' "$mode" >&2; exit 1
    fi
    case $mode in
        old_publication)
            want="the running runner predates the guarded publication: deploy once with the script of ${OLD_COMMIT:0:7} (the runner's own), then deploy again";;
        unknown_publication) want='cannot confirm guarded publication support';;
    esac
    grep -F "$want" "$testdir/$mode.out" || { /bin/cat "$testdir/$mode.out" >&2; exit 1; }
    [ ! -e "$RUNNER_TEST_LOG.volume" ]
    if grep -E 'wrq vm deploy-(hold|reload)' "$RUNNER_TEST_LOG"; then
        printf 'deploy requested a hold or switch before checking guarded publication\n' >&2; exit 1
    fi
done
# The hold survives fallback: the predecessor can finish the drain but cannot select a pending version.
if FAKE_DRAIN=publication_fallback deploy ok >"$testdir/publication-fallback.out" 2>&1; then
    printf 'deploy accepted a runner that fell back during drain\n' >&2; exit 1
fi
grep -F "the running runner predates the guarded publication: deploy once with the script of ${OLD_COMMIT:0:7}" \
    "$testdir/publication-fallback.out" || { /bin/cat "$testdir/publication-fallback.out" >&2; exit 1; }
[ -e "$RUNNER_TEST_LOG.drained" ]
[ ! -e "$RUNNER_TEST_LOG.volume" ]
[ ! -e "$RUNNER_TEST_LOG.hold" ]
grep -F 'wrq vm deploy-release' "$RUNNER_TEST_LOG"
if FAKE_DRAIN=expire FAKE_HOLD_LIMIT=1 deploy ok --hold-limit 1 >"$testdir/expired.out" 2>&1; then
    printf 'deploy succeeded after the hold expired\n' >&2; exit 1
fi
grep -F 'queue hold expired after 1m; queue released' "$testdir/expired.out"
[ ! -e "$RUNNER_TEST_LOG.reload" ]
[ ! -e "$RUNNER_TEST_LOG.version" ]
[ ! -e "$RUNNER_TEST_LOG.hold" ]
if deploy interrupted >"$testdir/interrupted.out" 2>&1; then
    printf 'deploy succeeded after losing the copy reply\n' >&2; exit 1
fi
[ ! -e "$RUNNER_TEST_LOG.reload" ]
placed=$(<"$RUNNER_TEST_LOG.version")
candidate="$RUNNER_TEST_LOG.volume/versions/$placed"
[ -x "$candidate/wrq" ]
grep -E '^deploy pending: deploying [0-9a-f-]+$' "$candidate/failed"
if FAKE_DRAIN=late-expiry FAKE_HOLD_LIMIT=1 deploy ok --hold-limit 1 >"$testdir/late-expiry.out" 2>&1; then
    printf 'deploy switched after expiry during publication\n' >&2; exit 1
fi
grep -F 'queue hold expired after 1m; queue released' "$testdir/late-expiry.out"
[ ! -e "$RUNNER_TEST_LOG.reload" ]
placed=$(<"$RUNNER_TEST_LOG.version")
grep -E '^deploy pending: deploying [0-9a-f-]+$' "$RUNNER_TEST_LOG.volume/versions/$placed/failed"
FAKE_DRAIN=finish deploy ok | tee "$testdir/deploy.out"
[ -e "$RUNNER_TEST_LOG.drained" ]
[ ! -e "$RUNNER_TEST_LOG.hold" ]
grep -F "now running 0.1.0-${FIXTURE_COMMIT:0:7}-" "$testdir/deploy.out"
grep -Ex "0\.1\.0-${FIXTURE_COMMIT:0:7}-[0-9]{8}T[0-9]{6}Z" "$RUNNER_TEST_LOG.version"
placed=$(<"$RUNNER_TEST_LOG.version")
grep -Fx "version = \"$placed\"" "$RUNNER_TEST_LOG.volume/versions/$placed/manifest.toml"
# A deploy ends by saying how the hosts that carry a client get the new one.
grep -F 'runner: on each Linux x86-64 host with a wrq client, run: wrq self-update' "$testdir/deploy.out"
grep -F -- '-v wrq-state:/var/lib/wrq' "$RUNNER_TEST_LOG" >/dev/null
grep -F 'cp -r /usr/local/share/wrq/ui' "$RUNNER_TEST_LOG.copy"
grep -F 'mv -T "$incoming" "$volume/versions/$version"' "$RUNNER_TEST_LOG.copy"
grep -E 'image rm localhost/wrq-runner:deploy-[0-9]{8}T[0-9]{6}Z$' "$RUNNER_TEST_LOG"
# The image was built for this deploy, labelled as a runner image, and no container was stopped or removed.
grep -E -- ' build .*--label wrq.pin=deploy-[0-9]{8}T[0-9]{6}Z' "$RUNNER_TEST_LOG"
if grep -E -- '^--context [^ ]+ (stop|rm|kill|restart) ' "$RUNNER_TEST_LOG"; then printf 'deploy touched a container\n' >&2; exit 1; fi
deploy cut >"$testdir/cut.out" 2>&1 || { printf 'cut reload did not succeed\n' >&2; exit 1; }
grep -F 'now running' "$testdir/cut.out"
[ -d "$RUNNER_TEST_LOG.volume/versions/$(cat "$RUNNER_TEST_LOG.version")" ] || { printf 'cut reload removed version\n' >&2; exit 1; }
deploy retry_reply >"$testdir/retry.out" 2>&1 || { printf 'retried reload did not succeed\n' >&2; exit 1; }
grep -F 'now running' "$testdir/retry.out"
if deploy ambiguous >"$testdir/ambiguous.out" 2>&1; then printf 'ambiguous refusal accepted\n' >&2; exit 1; fi
[ -d "$RUNNER_TEST_LOG.volume/versions/$(cat "$RUNNER_TEST_LOG.version")" ] || { printf 'ambiguous refusal removed version\n' >&2; exit 1; }
for mode in refused; do
    if deploy "$mode"; then printf 'deploy accepted a %s version\n' "$mode" >&2; exit 1; fi
    grep -E -- '--entrypoint rm .* -rf /var/lib/wrq/discarding-0\.1\.0-[0-9a-f]{7}-[0-9]{8}T[0-9]{6}Z$' "$RUNNER_TEST_LOG"
    [ -f "$RUNNER_TEST_LOG.switch-refused" ] || { printf 'concurrent switch was not checked\n' >&2; exit 1; }
    [ ! -d "$RUNNER_TEST_LOG.volume/versions/$(cat "$RUNNER_TEST_LOG.version")" ] || { printf 'unused version was kept\n' >&2; exit 1; }
    [ ! -d "$RUNNER_TEST_LOG.volume/discarding-$(cat "$RUNNER_TEST_LOG.version")" ] || { printf 'held version was kept\n' >&2; exit 1; }
done
if deploy unreachable >"$testdir/unknown.out" 2>&1; then printf 'unreachable runner accepted\n' >&2; exit 1; fi
grep -F 'given up:' "$testdir/unknown.out"
[ -d "$RUNNER_TEST_LOG.volume/versions/$(cat "$RUNNER_TEST_LOG.version")" ] || { printf 'unreachable runner lost version\n' >&2; exit 1; }
for mode in executable reported; do
    if deploy "$mode" >"$testdir/kept.out" 2>&1; then printf 'deploy accepted %s\n' "$mode" >&2; exit 1; fi
    [ -d "$RUNNER_TEST_LOG.volume/versions/$(cat "$RUNNER_TEST_LOG.version")" ] || { printf 'removed running version (%s)\n' "$mode" >&2; exit 1; }
    grep -F 'kept: the runner runs this version' "$testdir/kept.out"
done
if deploy inspect_failed >"$testdir/kept.out" 2>&1; then printf 'deploy accepted a failed inspection\n' >&2; exit 1; fi
[ -d "$RUNNER_TEST_LOG.volume/versions/$(cat "$RUNNER_TEST_LOG.version")" ] || { printf 'removed uninspected version\n' >&2; exit 1; }
grep -F 'cannot inspect the runner processes' "$testdir/kept.out"
if deploy restore_failed >"$testdir/kept.out" 2>&1; then printf 'deploy accepted a failed restore\n' >&2; exit 1; fi
[ -d "$RUNNER_TEST_LOG.volume/discarding-$(cat "$RUNNER_TEST_LOG.version")" ] || { printf 'failed restore lost held version\n' >&2; exit 1; }
grep -F 'restore it' "$testdir/kept.out"
if deploy lost; then printf 'deploy accepted a lost reload\n' >&2; exit 1; fi
if grep -F -- '--entrypoint rm' "$RUNNER_TEST_LOG"; then printf 'deploy removed a version that may be running\n' >&2; exit 1; fi
if WRQ_RECONNECT_SECS=1 deploy stuck 2>"$testdir/stuck.err"; then printf 'deploy accepted a runner that never switched\n' >&2; exit 1; fi
grep -F 'given up:' "$testdir/stuck.err"
if grep -F -- '--entrypoint rm' "$RUNNER_TEST_LOG"; then printf 'deploy removed a version the runner may roll back\n' >&2; exit 1; fi
for capability in false absent unreadable launcher-legacy launcher-unreadable; do
    if FAKE_CAPABILITY=$capability deploy ok >"$testdir/legacy.out" 2>&1; then
        printf 'deploy accepted capability %s\n' "$capability" >&2; exit 1
    fi
    grep -F 'systemctl --user restart wrq-runner-test.service' "$testdir/legacy.out"
    [ ! -e "$RUNNER_TEST_LOG.reload" ] && [ ! -e "$RUNNER_TEST_LOG.version" ]
done
if FAKE_SCHEMA=1 FAKE_LOAD=20.01 deploy ok >"$testdir/load.out" 2>&1; then
    printf 'deploy accepted a schema increase at high load\n' >&2; exit 1
fi
grep -F 'ledger_schema 1 -> 2' "$testdir/load.out"
grep -F 'above deploy_max_load 20' "$testdir/load.out"
[ ! -e "$RUNNER_TEST_LOG.reload" ] && [ ! -e "$RUNNER_TEST_LOG.version" ]
FAKE_SCHEMA=1 FAKE_LOAD=20.01 deploy ok --force | grep -F 'now running'
FAKE_CAPABILITY=absent deploy ok --force | grep -F 'now running'
if FAKE_CAPABILITY=absent WRQ_RECONNECT_SECS=0 WRQ_DEPLOY_REFUSAL_WAIT=0 deploy unsupported --force >"$testdir/unsupported.out" 2>&1; then
    printf 'deploy accepted a runner without target-bound reload\n' >&2; exit 1
fi
if [ -e "$RUNNER_TEST_LOG.version" ] || [ -e "$RUNNER_TEST_LOG.reload" ]; then
    printf 'deploy published or attempted a switch on an unsupported runner\n' >&2; exit 1
fi
grep -F 'unknown vm verb reload-version' "$testdir/unsupported.out"
grep -F 'systemctl --user restart wrq-runner-test.service' "$testdir/unsupported.out"
FAKE_SCHEMA=1 FAKE_LOAD=20.01 FAKE_LIMIT=21 deploy ok | grep -F 'now running'
FAKE_LOAD=99 deploy ok | grep -F 'now running'
ci_jobs='{"code":0,"jobs":[{"id":"ci-1","name":"soundness","phase":"Running","forgejo":{"project":"owner/repo"}},{"id":"ci-2","name":"gate","phase":"Stopping","forgejo":{"project":"owner/repo"}},{"id":"ci-3","name":"queued-ci","phase":"Queued","forgejo":{"project":"owner/repo"}},{"id":"dev-1","name":"local-test","phase":"Running"}]}'
if FAKE_JOBS=$ci_jobs WRQ_DEPLOY_JOBS_TIMEOUT_SECS=1 deploy ok >"$testdir/ci.out" 2>&1; then
    printf 'deploy accepted active Forgejo one-jobs\n' >&2; exit 1
fi
grep -F 'ci-1 owner/repo/soundness (Running)' "$testdir/ci.out"
grep -F 'ci-2 owner/repo/gate (Stopping)' "$testdir/ci.out"
if grep -E 'ci-3|dev-1' "$testdir/ci.out"; then exit 1; fi
if [ -e "$RUNNER_TEST_LOG.reload" ] || [ -e "$RUNNER_TEST_LOG.version" ]; then exit 1; fi
FAKE_JOBS=$ci_jobs deploy ok --force >"$testdir/ci-force.out" 2>&1
grep -F -- '--force: Forgejo one-jobs' "$testdir/ci-force.out"
grep -F 'now running' "$testdir/ci-force.out"
if FAKE_JOBS='{"code":0}' deploy ok >"$testdir/ci-unknown.out" 2>&1; then exit 1; fi
grep -F 'cannot establish whether Forgejo one-jobs are active' "$testdir/ci-unknown.out"
[ ! -e "$RUNNER_TEST_LOG.reload" ] && [ ! -e "$RUNNER_TEST_LOG.version" ]
for malformed in \
    '{"code":0,"jobs":[{}]}' \
    '{"code":0,"recovering":0,"jobs":[]}' \
    '{"code":0,"jobs":[{"id":"ci-1","name":"soundness","phase":"Ended"}]}' \
    '{"code":0,"jobs":[{"id":"ci-1","name":"soundness","phase":"running","forgejo":{"project":"owner/repo"}}]}' \
    '{"code":0,"jobs":[{"id":"ci-1","name":"soundness","phase":"Running","forgejo":false}]}'; do
    if FAKE_JOBS=$malformed deploy ok >"$testdir/ci-malformed.out" 2>&1; then
        printf 'deploy accepted malformed job data: %s\n' "$malformed" >&2; exit 1
    fi
    grep -F 'cannot establish whether Forgejo one-jobs are active' "$testdir/ci-malformed.out"
    if [ -e "$RUNNER_TEST_LOG.reload" ] || [ -e "$RUNNER_TEST_LOG.version" ]; then exit 1; fi
done
FAKE_JOBS=$(jq -c '.jobs |= .[2:]' <<< "$ci_jobs") deploy ok | grep -F 'now running'
grep -F 'wrq vm ls-active' "$RUNNER_TEST_LOG"
if grep -E 'wrq vm ls$' "$RUNNER_TEST_LOG"; then exit 1; fi
for source in env flag; do
    args=()
    if [ "$source" = env ]; then deadline=1; env_deadline=1; else deadline=2; env_deadline=3; args=(--jobs-timeout-secs 2); fi
    if FAKE_LIST=slow WRQ_DEPLOY_JOBS_TIMEOUT_SECS=$env_deadline deploy ok "${args[@]}" >"$testdir/ci-timeout.out" 2>&1; then exit 1; fi
    grep -F "wrq vm ls-active timed out after ${deadline}s" "$testdir/ci-timeout.out"
    [ ! -e "$RUNNER_TEST_LOG.reload" ] && [ ! -e "$RUNNER_TEST_LOG.version" ]
done
if FAKE_LIST=unsupported deploy ok >"$testdir/ci-unsupported.out" 2>&1; then exit 1; fi
grep -F 'cannot establish whether Forgejo one-jobs are active' "$testdir/ci-unsupported.out"
[ ! -e "$RUNNER_TEST_LOG.reload" ] && [ ! -e "$RUNNER_TEST_LOG.version" ]
if grep -E 'wrq vm ls$' "$RUNNER_TEST_LOG"; then exit 1; fi
if deploy ok --jobs-timeout-secs 0 >"$testdir/ci-invalid.out" 2>&1; then exit 1; fi
grep -F 'jobs timeout must be a positive whole number of seconds' "$testdir/ci-invalid.out"
[ ! -e "$RUNNER_TEST_LOG.built" ]
if deploy progressing >"$testdir/progress.out" 2>&1; then
    printf 'deploy accepted a candidate still recovering\n' >&2; exit 1
fi
grep -F 'still starting: step reconcile 2/3, progressing' "$testdir/progress.out"
grep -F 'wrq version --runner' "$testdir/progress.out"
if deploy fallback >"$testdir/fallback.out" 2>&1; then
    printf 'deploy accepted a candidate the launcher gave up\n' >&2; exit 1
fi
grep -F 'given up: no startup step progressed; running 0.1.0' "$testdir/fallback.out"
for mode in stale static; do
    if WRQ_RECONNECT_SECS=0 deploy "$mode" >"$testdir/$mode.out" 2>&1; then exit 1; fi
    grep -F 'given up:' "$testdir/$mode.out"
    if grep -F 'still starting:' "$testdir/$mode.out"; then exit 1; fi
done
if WRQ_READY_STALL_SECS=1 FAKE_STALL=20 WRQ_RECONNECT_SECS=3 deploy progressing >"$testdir/host-stall.out" 2>&1; then exit 1; fi
grep -F 'still starting: step reconcile 2/3, progressing' "$testdir/host-stall.out"
# Keep the diagnostic path copyable in the verdict, not just in the initial reload reply.
if deploy missing_manifest >"$testdir/manifest.out" 2>&1; then exit 1; fi
full=$(<"$RUNNER_TEST_LOG.version")
grep -Fx "runner: given up: wrq: version $full is refused (cannot read /var/lib/wrq/versions/$full/manifest.toml); running 0.1.0-${FIXTURE_COMMIT:0:7}" "$testdir/manifest.out"
# A real switch check can take 10 s. Cross the old 5 s probe limit without waiting all 10.
if deploy slow_refusal >"$testdir/slow.out" 2>&1; then exit 1; fi
grep -F 'candidate check timed out' "$testdir/slow.out"
[ -f "$RUNNER_TEST_LOG.switch-refused" ]
if WRQ_BIN=/nonexistent deploy ok 2>"$testdir/client.err"; then printf 'deploy ran with no client\n' >&2; exit 1; fi
grep -F 'no wrq client' "$testdir/client.err"
