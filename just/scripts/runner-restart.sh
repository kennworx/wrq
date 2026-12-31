# Sourced by runner.sh restart on the Podman host. Only the coordinator probes
# may use a remote context; the Quadlet and its container are always local.
. just/scripts/runner-deploy.sh

docker=(docker --host "unix://${WRQ_CI_SOCKET:-${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/podman/podman.sock}")
container=$name
hold_reason=
hold_limit=0
deploy_jobs_timeout_secs=5

restart_refuse() {
    printf 'runner: refusing restart: %s\n' "$1" >&2
    return 1
}

restart_bind() {
    local info id owner managed version
    info=$(deploy_probe 5 "${docker[@]}" container inspect --format \
        '{{.Id}} {{index .Config.Labels "wrq.runner"}} {{index .Config.Labels "PODMAN_SYSTEMD_UNIT"}}' "$container") || return 1
    read -r id owner managed <<< "$info"
    [[ -n $id && $owner == "$container" && $managed == "$unit" ]] || return 1
    version=$(deploy_probe 5 "${docker[@]}" exec "$id" wrq version) || return 1
    [[ $version =~ \(protocol\ ([0-9]+)(,\ build\ .+)?\)$ ]] || return 1
    client_protocol=${BASH_REMATCH[1]}
    [[ $client_protocol == 6 ]] || return 1
    name=$id
}

restart_request() {
    if [[ -n ${coordinator_id:-} ]]; then
        local docker=("${coordinator[@]}") name=$coordinator_id client_protocol=$coordinator_protocol
    fi
    deploy_request "$@"
}

restart_hold() {
    restart_request queue-status | jq -ec 'select(.code == 0 and .recovering == null and .progress == "") | .queue_hold
        | select(.since | type == "string") | select(.reason | type == "string")'
}

restart_runner_info() {
    deploy_request runner-info info | jq -ec --argjson protocol "$client_protocol" '
        select(.error == null and .version == $protocol)
        | [.host, .instance] | select(all(.[]; type == "string" and length > 0))'
}

restart_pool_binding() {
    local address context target id
    address=$(restart_request pool-runner-address "$pool_host" | jq -ec '
        select(.code == 0 and .recovering == null) | .pool_runner_address
        | select(type == "array" and length == 2 and all(.[]; type == "string" and length > 0))') || return 1
    context=$(jq -r '.[0]' <<< "$address")
    target=$(jq -r '.[1]' <<< "$address")
    id=$(deploy_probe 5 "${coordinator[@]}" exec "$coordinator_id" docker --context "$context" \
        container inspect --format '{{.Id}}' "$target") || return 1
    [[ $id == "$name" ]] || return 1
    if [[ ${1:-} == ready ]]; then
        # Inspect only proves the address. Exercise the coordinator's runner RPC on that ID.
        local docker=("${coordinator[@]}" exec -i "$coordinator_id" docker --context "$context")
        local name=$id client_protocol=$coordinator_protocol
        [[ $(restart_runner_info) == "$runner_info" ]]
    fi
}

restart_check_local_ci() {
    local jobs id
    jobs=$(deploy_probe 5 "${docker[@]}" container ls --filter "label=wrq.runner=$runner_instance" \
        --format '{{.Label "wrq.job"}}') || restart_refuse 'cannot list the runner’s live containers'
    # A job can be ended as host lost in the ledger while its one-job still runs.
    while IFS= read -r id; do
        if [[ $id == ci-* ]]; then
            restart_refuse "Forgejo one-job $id still has a live container on this runner"
        fi
    done <<< "$jobs"
}

restart_ready() {
    if [[ -n ${coordinator_id:-} ]]; then
        restart_pool_binding ready
    else
        deploy_version | jq -e '.recovering == null and (.progress | startswith("service up,"))' >/dev/null
    fi
}

[[ $# == 0 || $# == 2 ]] || restart_refuse 'use just runner-restart [COORDINATOR_CONTEXT COORDINATOR_CONTAINER]'
restart_bind || restart_refuse 'run on the Podman host as the account that owns the running Quadlet unit (requires protocol 6)'
old_id=$name
coordinator_id=
pool_host=
if [[ $# == 2 ]]; then
    [[ -n $1 && -n $2 ]] || restart_refuse 'both the coordinator context and container are required'
    coordinator=(docker --context "$1")
    coordinator_id=$(deploy_probe 5 "${coordinator[@]}" container inspect --format '{{.Id}}' "$2") &&
        [[ -n $coordinator_id ]] &&
        version=$(deploy_probe 5 "${coordinator[@]}" exec "$coordinator_id" wrq version) &&
        [[ $version =~ \(protocol\ ([0-9]+)(,\ build\ .+)?\)$ ]] || restart_refuse 'cannot identify the pool coordinator'
    coordinator_protocol=${BASH_REMATCH[1]}
    [[ $coordinator_protocol == "$client_protocol" ]] || restart_refuse 'manager and runner protocols differ'
    runner_info=$(restart_runner_info) || restart_refuse 'cannot identify the standalone runner'
    pool_host=$(jq -r '.[0]' <<< "$runner_info")
    runner_instance=$(jq -r '.[1]' <<< "$runner_info")
    restart_pool_binding || restart_refuse 'the pool coordinator does not address this runner'
fi
hold_reason="planned runner restart $(date -u +%FT%TZ)"
# Leave the manual hold in place until the operator verifies the running build and config.
reply=$(restart_request queue-hold) && hold=$(restart_hold) &&
    jq -e --argjson hold "$hold" '.code == 0 and .queue_hold == $hold' <<< "$reply" >/dev/null ||
    restart_refuse 'cannot confirm a durable manual queue hold; check queue status before retrying'
printf 'runner: queue held; leave it held until the restarted runner is ready and verified\n'
deploy_check_forgejo restart_refuse restart_request "$pool_host"
if [[ -n $pool_host ]]; then restart_check_local_ci; fi
[[ $(restart_hold) == "$hold" ]] || restart_refuse 'queue hold changed; retry with admission held'

deploy_probe 360 systemctl --user restart "$unit" || {
    printf 'runner: restart not confirmed; leave the queue held and check %s\n' "$unit" >&2
    exit 1
}
end=$((SECONDS + ${WRQ_RECONNECT_SECS:-600}))
while :; do
    if restart_bind 2>/dev/null && [[ $name != "$old_id" ]] && restart_ready 2>/dev/null &&
        [[ $(restart_hold) == "$hold" ]]; then
        printf 'runner: service up; queue remains held. Verify the running build and config before releasing it.\n'
        break
    fi
    if [ "$SECONDS" -ge "$end" ]; then
        printf 'runner: cannot confirm readiness with the original queue hold; check the runner and queue status\n' >&2
        exit 1
    fi
    sleep "${WRQ_DEPLOY_POLL_SECS:-2}"
done
