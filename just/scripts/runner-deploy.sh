# Sourced by runner.sh deploy. Keep machine-readable probes local to the Docker context;
# an HTTP URL in the client config may point at a different runner.
deploy_probe() {
    local deadline=$1; shift
    node -e '
        const { spawnSync } = require("node:child_process");
        const timeout = Number(process.argv[1]) * 1000;
        const res = spawnSync(process.argv[2], process.argv.slice(3), { stdio: "inherit", timeout });
        if (res.error && res.error.code === "ETIMEDOUT") process.exit(124);
        process.exit(res.status ?? 1);
    ' "$deadline" "$@"
}

deploy_request() {
    local verb=$1 deadline=5
    case $verb in
        reload-version|deploy-reload) deadline=30;;
        ls-active) deadline=$deploy_jobs_timeout_secs;;
    esac
    jq -nc --arg verb "$verb" --argjson protocol "$client_protocol" --arg target "${2:-}" \
        --arg reason "${hold_reason:-}" --argjson limit "${hold_limit:-0}" \
        '{verb:$verb, version:$protocol, after:0, id:(if $target == "" then null else $target end)} +
         (if $reason == "" then {} else {reason:$reason, hold_limit_minutes:$limit} end)' |
        deploy_probe "$deadline" "${docker[@]}" exec -i "$name" wrq vm "$verb"
}

deploy_version() {
    deploy_request version 2>/dev/null |
        jq -ec 'select(.code == 0 and (.runner_version | type == "string" and length > 0))'
}

deploy_risk() {
    if [ -z "$force" ]; then
        printf 'runner: refusing deploy: %s (override with --force)\n' "$1" >&2
        return 1
    fi
    printf 'runner: --force: %s\n' "$1" >&2
}

deploy_check_forgejo() {
    local reply jobs status=0 risk=${1:-deploy_risk} request=${2:-deploy_request} host=${3:-}
    reply=$("$request" ls-active 2>/dev/null) || status=$?
    if [ "$status" -eq 124 ]; then
        "$risk" "cannot establish whether Forgejo one-jobs are active: wrq vm ls-active timed out after ${deploy_jobs_timeout_secs}s"
        return
    fi
    if [ "$status" -ne 0 ] || ! jobs=$(jq -ers --arg host "$host" '
        def valid_job:
            type == "object"
            and (.id | type == "string") and (.name | type == "string")
            and (.phase | IN("Queued", "Running", "Stopping"))
            and (.forgejo == null or (.forgejo | type == "object" and (.project | type == "string")));
        select(length == 1) | .[0]
        | select(.code == 0 and .recovering == null and (.jobs | type == "array"))
        | select(all(.jobs[]; valid_job))
        | [.jobs[] | select(.forgejo != null and (.phase == "Running" or .phase == "Stopping"))
           | select($host == "" or .host == $host or (.host | type != "string" or length == 0))
           | "\(.id) \(.forgejo.project)/\(.name) (\(.phase))"] | join(", ")' <<< "$reply"); then
        "$risk" 'cannot establish whether Forgejo one-jobs are active: no usable wrq vm ls-active reply'
    elif [ -n "$jobs" ]; then
        "$risk" "Forgejo one-jobs may lose their filtering socket: $jobs; hold the queue and let them finish"
    fi
}

# The exec wire protocol did not change when deploy started marking candidates as pending.
# Use the running service's commit, not the image launcher or the installed client.
deploy_check_publication() {
    local running=$1 guarded commit
    guarded=$(git rev-list --max-parents=0 HEAD 2>/dev/null | head -n 1 || true)
    [ -n "$guarded" ] || guarded=f2fed2b21ae94bcba412706a6aa0cf439a9c8117
    if [[ $running =~ ^v?[0-9]+\.[0-9]+\.[0-9]+-([0-9a-f]{7})(-[0-9]{8}T[0-9]{6}Z)?$ ]]; then
        commit=${BASH_REMATCH[1]}
        if git merge-base --is-ancestor "$guarded" "$commit^{commit}" 2>/dev/null; then
            return 0
        fi
        if git merge-base --is-ancestor "$commit^{commit}" "$guarded" 2>/dev/null; then
            printf "runner: refusing deploy: the running runner predates the guarded publication: deploy once with the script of %s (the runner's own), then deploy again\n" "$commit" >&2
            return 1
        fi
    fi
    printf 'runner: refusing deploy: cannot confirm guarded publication support for %s; ensure this checkout has the running commit and its history\n' "${running:-the unknown running version}" >&2
    return 1
}

deploy_precheck() {
    local reply path launcher facts load limit host_toml old_schema new_schema
    reply=$(deploy_version) || reply='{}'
    predecessor=$(jq -r '.runner_version // empty' <<< "$reply")
    path=$(jq -r '.runner_client_path // empty' <<< "$reply")
    launcher=$(deploy_probe 5 "${docker[@]}" exec "$name" /proc/1/exe version --check 2>/dev/null) || launcher='{}'
    facts='{}'
    case $path in
        /usr/local/bin/wrq|"/var/lib/wrq/versions/$predecessor/wrq")
            facts=$(deploy_probe 5 "${docker[@]}" exec "$name" "$path" version --check 2>/dev/null) || facts='{}';;
    esac
    old_schema=$(jq -er '.ledger_schema | select(type == "number" and . >= 0 and . == floor)' <<< "$facts") || old_schema=
    new_schema=$(deploy_probe 5 "${volume_runner[@]}" --entrypoint wrq "$image" version --check |
        jq -er '.ledger_schema | select(type == "number" and . >= 0 and . == floor)') || return 1
    read -r load _ <<< "$(deploy_probe 5 "${docker[@]}" exec "$name" cat /proc/loadavg 2>/dev/null || true)"
    host_toml=$(deploy_probe 5 "${docker[@]}" exec "$name" cat /etc/wrq/host.toml 2>/dev/null) &&
        limit=$(awk '
            /^[[:space:]]*\[/ { in_sub = 1; next }
            !in_sub && /^[[:space:]]*deploy_max_load[[:space:]]*=/ {
                v = $0; sub(/^[^=]*=/, "", v); sub(/[[:space:]]*#.*$/, "", v)
                gsub(/^[[:space:]]+|[[:space:]]+$/, "", v)
                found = 1; val = v
            }
            END {
                if (!found) { print 20; exit 0 }
                if (val !~ /^[0-9]+(\.[0-9]+)?$/) {
                    print "runner: deploy_max_load must be a non-negative finite number" > "/dev/stderr"
                    exit 1
                }
                print val
            }
        ' <<< "$host_toml") || limit=
    printf 'runner: ledger_schema %s -> %s; host load (1 minute) %s; deploy_max_load %s\n' \
        "${old_schema:-unavailable}" "$new_schema" "${load:-unavailable}" "${limit:-unavailable}"
    if ! jq -e '.handover == true' <<< "$reply" >/dev/null ||
        ! jq -e '.handover == true' <<< "$launcher" >/dev/null; then
        deploy_risk "legacy or unverified predecessor/launcher: use an updated runner image and on the Podman host run systemctl --user restart $unit; see mdbook/operating/runner-maintenance.md" || return 1
    fi
    # --force skips the drain and does not publish a pending marker.
    if [ -z "$force" ]; then deploy_check_publication "$predecessor" || return 1; fi
    if [ -z "$old_schema" ]; then
        deploy_risk 'cannot establish the running ledger_schema' || return 1
    elif [ "$new_schema" -gt "$old_schema" ]; then
        if ! [[ $load =~ ^[0-9]+([.][0-9]+)?$ ]] || [ -z "$limit" ]; then
            deploy_risk 'cannot verify host load against deploy_max_load for a schema increase' || return 1
        elif LC_ALL=C awk -v load="$load" -v limit="$limit" 'BEGIN { exit !(load + 0 > limit + 0) }'; then
            deploy_risk "schema increase at host load $load, above deploy_max_load $limit" || return 1
        fi
    fi
    # A targetless request cannot schedule a switch. Require the new handler's reply
    # before making the candidate visible to ordinary reload, even with --force.
    if ! reply=$(deploy_request reload-version 2>/dev/null) ||
        ! jq -e '.code == 64 and .error == "reload-version requires a target"' <<< "$reply" >/dev/null 2>&1; then
        printf 'runner: refusing deploy: cannot confirm target-bound reload support (%s); use the updated image and on the Podman host run systemctl --user restart %s\n' \
            "$(jq -r '.error // "no usable reply"' <<< "$reply" 2>/dev/null || printf 'no usable reply')" "$unit" >&2
        return 1
    fi
}

deploy_release_hold() {
    [ -z "$hold_reason" ] && return 0
    if ! deploy_request deploy-release | jq -e '.code == 0' >/dev/null; then
        printf 'runner: cannot confirm release; check wrq queue status\n' >&2
    fi
}

deploy_drain() {
    local reply
    hold_reason="deploying $(node -e 'console.log(require("node:crypto").randomUUID())')"
    if reply=$(deploy_request deploy-hold) && jq -e --arg reason "$hold_reason" '.code == 0 and .queue_hold.reason == $reason' <<< "$reply" >/dev/null; then
        printf 'runner: waiting for running jobs (hold limit: %s minutes; 0 is unlimited)\n' "$hold_limit"
        while reply=$(deploy_request deploy-reload) && jq -e '.code == 0' <<< "$reply" >/dev/null; do
            if ! jq -e '.progress == "waiting"' <<< "$reply" >/dev/null; then return 0; fi
            sleep "${WRQ_DEPLOY_POLL_SECS:-2}"
        done
    fi
    printf 'runner: %s; retry, increase --hold-limit, or use --force\n' \
        "$(jq -r '.error // "cannot confirm deploy hold or drain"' <<< "${reply:-'{}'}")" >&2
    return 1
}

deploy_startup_evidence() {
    local evidence='dir=/var/lib/wrq/versions/$1
if [ -f "$dir/failed" ]; then
    jq -Rs "select(startswith(\"deploy pending: \") | not) | {failure: .}" "$dir/failed"
elif [ -f "$dir/bad" ]; then
    jq -Rs "{failure: (split(\"\n\")[1:] | join(\"\n\"))}" "$dir/bad"
elif [ "$2" = live ] && report=$(/usr/local/bin/wrqd --startup-evidence 2>/dev/null); then
    pid=$(printf "%s\n" "$report" | jq -er --arg v "$1" "select(.version == \$v) | .pid | select(type == \"number\" and . > 1 and . == floor)") || exit 0
    token=$(printf "%s\n" "$report" | jq -er ".token | strings | select(length > 0)") || exit 0
    [ "$(readlink "/proc/$pid/exe")" = "$dir/wrq" ] || exit 0
    tr "\000" "\n" < "/proc/$pid/environ" | grep -Fxq "WRQ_STARTUP_TOKEN=$token" || exit 0
    env=$(tr "\000" "\n" < /proc/1/environ) || exit 0
    printf "%s\n" "$env" | jq -Rs --argjson report "$report" "
        def secs(\$key): split(\"\n\") | map(select(startswith(\$key + \"=\")) | split(\"=\")[1] |
            select(test(\"^[0-9]+$\")) | tonumber) | first // null;
        \$report + {stall: (secs(\"WRQ_READY_STALL_SECS\") // secs(\"WRQ_READY_SECS\") // 120)}"
fi'
    deploy_probe 5 "${docker[@]}" exec "$name" sh -c "$evidence" startup-evidence "$version" live 2>/dev/null ||
        deploy_probe 5 "${read_volume[@]}" --entrypoint sh "$image" -c "$evidence" startup-evidence "$version" offline 2>/dev/null
}

# Format only verdict text; all probes, comparisons and paths use the full name.
deploy_version_label() {
    local pattern='^v?([0-9]+\.[0-9]+\.[0-9]+-[[:xdigit:]]{7})(-[0-9]{8}T[0-9]{6}Z)?$'
    if [[ $1 =~ $pattern ]]; then
        printf '%s%s' "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"
    else
        printf '%s' "$1"
    fi
}

deploy_wait() {
    local reload_status=$1 reason=$2 reply current= report step= count= total= last_step= last_count=-1 identity= last_identity= progress_at=-1
    local end=$((SECONDS + ${WRQ_RECONNECT_SECS:-600})) refusal_end=$((SECONDS + ${WRQ_DEPLOY_REFUSAL_WAIT:-60}))
    local failure= declined= shown
    if [ "$reload_status" -eq 64 ]; then
        case $reason in *"version $version is refused"*) declined=yes;; esac
    fi
    while :; do
        reply=$(deploy_version) || reply='{}'
        current=$(jq -r '.runner_version // empty' <<< "$reply")
        # The read-only volume probe also works while the unit has no running container.
        report=$(deploy_startup_evidence) || report=
        report=${report:-'{}'}
        if failure=$(jq -er '.failure | strings' <<< "$report"); then
            reason=${failure:-startup refused (empty failure marker)}
            break
        fi
        report=$(jq -ec --arg version "$version" 'select(.version == $version and (.step | type == "string"))' <<< "$report") || report='{}'
        step=$(jq -r '.step // empty' <<< "$report")
        if [ "$current" = "$version" ] && jq -e '.recovering == null and (.progress | startswith("service up,"))' <<< "$reply" >/dev/null 2>&1; then
            printf 'runner: on each Linux x86-64 host with a wrq client, run: wrq self-update\n'
            printf 'runner: now running %s\n' "$(deploy_version_label "$version")"
            return 0
        fi
        if [ -n "$step" ] && [ "$step" != 'service up' ]; then
            count=$(jq -r '.count | select(type == "number" and . >= 0 and . == floor)' <<< "$report")
            identity=$(jq -c '[.pid,.token,.handover_id]' <<< "$report")
            if [ "$identity" != "$last_identity" ]; then
                # The first sample establishes identity, not motion or freshness.
                last_identity=$identity
                last_step=$step
                last_count=${count:--1}
                progress_at=-1
            elif [ "$step" != "$last_step" ] || [ "${count:--1}" -gt "$last_count" ]; then
                last_step=$step
                last_count=${count:--1}
                progress_at=$SECONDS
            fi
            total=
            if [ "$step" = reconcile ] && [ "$current" = "$version" ]; then
                total=$(jq -r '.recovering // empty' <<< "$reply")
            fi
        fi
        if [ -n "$declined" ] && [ "$SECONDS" -ge "$refusal_end" ] && older_version "$current"; then
            if discard; then printf 'runner: refused version %s removed\n' "$(deploy_version_label "$version")" >&2; fi
            break
        fi
        if [ "$SECONDS" -ge "$end" ]; then
            # Only the launcher gives up a start. Its stall window defines whether observed
            # motion is recent; even with stall detection disabled, don't report old motion.
            if [ -z "$declined" ] && [ -n "$step" ] && [ "$step" != 'service up' ] && [ "$progress_at" -ge 0 ] &&
                jq -e --argjson age "$((SECONDS - progress_at))" '$age < (if .stall == 0 then 120 else .stall end)' <<< "$report" >/dev/null; then
                shown=$step
                if [ -n "$count" ]; then shown="$step $count/${total:-?}"; fi
                printf 'runner: watch with wrq version --runner and the runner log\nrunner: still starting: step %s, progressing\n' "$shown" >&2
                return 1
            fi
            if [ "$reload_status" -eq 0 ] || [ "$reload_status" -eq 69 ]; then
                reason='deploy stopped waiting without confirmation of readiness; check wrq version --runner and the runner log'
            fi
            break
        fi
        sleep "${WRQ_DEPLOY_POLL_SECS:-2}"
    done
    if [ -z "$current" ]; then
        current="unconfirmed (before deploy: $(deploy_version_label "${predecessor:-unavailable}"))"
    else
        current=$(deploy_version_label "$current")
    fi
    # The reason may contain a full version in a path the operator needs to copy.
    printf 'runner: given up: %s; running %s\n' "${reason//$'\n'/ }" "$current" >&2
    return 1
}
