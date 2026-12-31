#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp
fixture=$(mktemp -d "$PWD/tmp/runner-restart-XXXXXX")
trap 'rm -rf "$fixture"' EXIT
export fixture WRQ_RUNNER_CONTAINER=wrq-test WRQ_CI_SOCKET=/fixture/podman.sock
export WRQ_RECONNECT_SECS=2 WRQ_DEPLOY_POLL_SECS=0
export PATH="$fixture:$PATH"
cat > "$fixture/docker" <<'DOCKER'
#!/usr/bin/env bash
set -eu
case "$1 $2" in
    '--host unix:///fixture/podman.sock') endpoint=local;;
    '--context coordinator-context') endpoint=coordinator;;
    '--context wrong-context') endpoint=wrong;;
    *) exit 1;;
esac
shift 2
case "$*" in
    'container inspect --format '*wrq-test)
        id=old-id; [[ ! -e $fixture/restarted ]] || id=new-id
        printf '%s wrq-test wrq-test.service\n' "$id";;
    'container inspect --format {{.Id}} pool-coordinator')
        [[ $endpoint != local ]]
        echo coordinator-id;;
    'exec coordinator-id docker --context runner-context container inspect --format {{.Id}} wrq-test')
        [[ $endpoint == coordinator ]]
        if [[ -e $fixture/restarted ]]; then echo new-id; else echo old-id; fi;;
    'exec -i coordinator-id docker --context runner-context exec -i new-id wrq vm runner-info')
        [[ $endpoint == coordinator && -e $fixture/restarted ]]
        read -r request
        [[ $(jq -r .version <<< "$request") == 6 ]]
        echo '{"version":6,"host":"pool-host","instance":"runner-instance","error":null}';;
    'exec '*' wrq version')
        protocol=6
        if [[ ${scenario:-} == old || ( $endpoint == coordinator && ${scenario:-} == old-manager ) ]]; then protocol=5; fi
        if [[ $endpoint == local && $2 == new-id && ${scenario:-} == incompatible ]]; then protocol=7; fi
        if [[ $endpoint == coordinator ]]; then
            printf 'wrq 0.1.0 (protocol %s, build abcd123)\n' "$protocol"
        else
            printf 'wrq 0.1.0 (protocol %s)\n' "$protocol"
        fi;;
    'container ls '*)
        [[ $endpoint == local ]]
        if [[ ${scenario:-} == orphan ]]; then echo ci-orphan; fi;;
    'exec -i '*)
        read -r request
        verb=$(jq -r .verb <<< "$request")
        if [[ ${pool:-} == yes && $verb != runner-info ]]; then [[ $endpoint != local && $3 == coordinator-id ]]; fi
        case $verb in
            runner-info)
                [[ $endpoint == local && ${pool:-} == yes ]]
                [[ $(jq -r .version <<< "$request") == 6 ]]
                echo '{"version":6,"host":"pool-host","instance":"runner-instance","error":null}';;
            pool-runner-address)
                [[ $(jq -r .id <<< "$request") == pool-host ]]
                echo '{"code":0,"pool_runner_address":["runner-context","wrq-test"]}';;
            queue-hold)
                if [[ ! -e $fixture/hold ]]; then
                    jq -c '{since:"1970-01-01T00:00:00.001Z",reason:.reason}' <<< "$request" > "$fixture/hold"
                fi
                jq -c '{code:0,queue_hold:.}' "$fixture/hold";;
            queue-status)
                jq -c --arg progress "${hold_progress:-}" '{code:0,queue_hold:.,progress:$progress}' "$fixture/hold";;
            ls-active)
                [[ -s $fixture/hold ]]
                if [[ ${scenario:-} == mid-exec ]]; then
                    echo '{"code":0,"jobs":[{"id":"ci-1","name":"gate","phase":"Running","forgejo":{"project":"owner/repo"}}]}'
                elif [[ ${scenario:-} == unavailable ]]; then
                    echo '{"code":0,"recovering":1,"jobs":[]}'
                elif [[ ${scenario:-} == pool-active ]]; then
                    echo '{"code":0,"jobs":[{"id":"ci-pool","name":"gate","host":"pool-host","phase":"Running","forgejo":{"project":"owner/repo"}}]}'
                elif [[ ${scenario:-} == pool-other ]]; then
                    echo '{"code":0,"jobs":[{"id":"ci-other","name":"gate","host":"another-host","phase":"Stopping","forgejo":{"project":"owner/repo"}}]}'
                else
                    echo '{"code":0,"jobs":[{"id":"ci-2","name":"gate","phase":"Queued","forgejo":{"project":"owner/repo"}}]}'
                fi;;
            version)
                [[ -e $fixture/restarted && $3 == new-id ]]
                if [[ ${scenario:-} == no-readiness ]]; then
                    echo '{"code":0,"runner_version":"test","recovering":1,"progress":"reconcile"}'
                else
                    echo '{"code":0,"runner_version":"test","progress":"service up, since 1970-01-01T00:00:00.001Z"}'
                fi;;
            *) exit 1;;
        esac;;
    *) exit 1;;
esac
DOCKER
cat > "$fixture/systemctl" <<'SYSTEMCTL'
#!/usr/bin/env bash
set -eu
[[ $* == '--user restart wrq-test.service' && -s $fixture/hold ]]
touch "$fixture/restarted"
if [[ ${scenario:-} == lost-hold ]]; then printf 'null\n' > "$fixture/hold"; fi
SYSTEMCTL
chmod +x "$fixture/docker" "$fixture/systemctl"

if [[ ${1:-} == mid-exec ]]; then
    if scenario=mid-exec just runner-restart > "$fixture/result" 2>&1; then exit 1; fi
    grep -F 'ci-1 owner/repo/gate (Running)' "$fixture/result" || { cat "$fixture/result"; exit 1; }
    [[ ! -e $fixture/restarted && -s $fixture/hold ]]
    exit
fi
if scenario=old just runner-restart > "$fixture/result" 2>&1; then exit 1; fi
# r[verify cluster.restart-protocol]
grep -F 'requires protocol 6' "$fixture/result"
[[ ! -e $fixture/restarted && ! -e $fixture/hold ]]
if hold_progress='deploy hold limit: unlimited' just runner-restart > "$fixture/result" 2>&1; then exit 1; fi
# r[verify cluster.restart-hold]
grep -F 'cannot confirm a durable manual queue hold' "$fixture/result"
[[ ! -e $fixture/restarted ]]
if scenario=unavailable just runner-restart > "$fixture/result" 2>&1; then exit 1; fi
grep -F 'cannot establish whether Forgejo one-jobs are active' "$fixture/result"
[[ ! -e $fixture/restarted ]]
original_hold=$(<"$fixture/hold")
# r[verify cluster.restart-readiness]
just runner-restart | grep -F 'service up'
[[ -e $fixture/restarted && $(<"$fixture/hold") == "$original_hold" ]]
rm "$fixture/restarted"
if scenario=no-readiness WRQ_RECONNECT_SECS=0 just runner-restart > "$fixture/result" 2>&1; then exit 1; fi
grep -F 'cannot confirm readiness' "$fixture/result"
[[ -e $fixture/restarted && $(<"$fixture/hold") == "$original_hold" ]]
rm "$fixture/restarted"
if scenario=lost-hold WRQ_RECONNECT_SECS=0 just runner-restart > "$fixture/result" 2>&1; then exit 1; fi
# r[verify cluster.restart-readiness]
grep -F 'cannot confirm readiness' "$fixture/result"
[[ -e $fixture/restarted ]]
rm "$fixture/restarted" "$fixture/hold"

export pool=yes
if scenario=old-manager just runner-restart coordinator-context pool-coordinator > "$fixture/result" 2>&1; then exit 1; fi
# r[verify cluster.restart-protocol]
grep -F 'manager and runner protocols differ' "$fixture/result"
[[ ! -e $fixture/restarted && ! -e $fixture/hold ]]
if just runner-restart wrong-context pool-coordinator > "$fixture/result" 2>&1; then exit 1; fi
grep -F 'coordinator does not address this runner' "$fixture/result" || { cat "$fixture/result"; exit 1; }
[[ ! -e $fixture/restarted && ! -e $fixture/hold ]]
if scenario=pool-active just runner-restart coordinator-context pool-coordinator > "$fixture/result" 2>&1; then exit 1; fi
# r[verify cluster.restart-hold]
grep -F 'ci-pool owner/repo/gate (Running)' "$fixture/result"
[[ ! -e $fixture/restarted && -s $fixture/hold ]]
original_hold=$(<"$fixture/hold")
if scenario=orphan just runner-restart coordinator-context pool-coordinator > "$fixture/result" 2>&1; then exit 1; fi
grep -F 'ci-orphan' "$fixture/result"
[[ ! -e $fixture/restarted && $(<"$fixture/hold") == "$original_hold" ]]
scenario=pool-other just runner-restart coordinator-context pool-coordinator | grep -F 'service up'
[[ -e $fixture/restarted && $(<"$fixture/hold") == "$original_hold" ]]
rm "$fixture/restarted"
if scenario=incompatible WRQ_RECONNECT_SECS=0 just runner-restart coordinator-context pool-coordinator > "$fixture/result" 2>&1; then
    printf 'restart accepted a replacement the coordinator cannot speak to\n' >&2
    exit 1
fi
grep -F 'cannot confirm readiness' "$fixture/result"
[[ -e $fixture/restarted && $(<"$fixture/hold") == "$original_hold" ]]
