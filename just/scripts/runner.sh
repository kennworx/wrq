#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
. just/scripts/wrq-context.sh
docker=(docker --context "$(wrq_context)")
name=${WRQ_RUNNER_CONTAINER:-${WRQ_RUNNER_NAME:-wrq-runner}}
image=${WRQ_RUNNER_IMAGE:-localhost/wrq-runner:latest}
state=${WRQ_RUNNER_STATE_VOLUME:-wrq-state}
config=${WRQ_RUNNER_CONFIG_VOLUME:-wrq-config}
socket=${WRQ_CI_SOCKET:-/run/user/1000/podman/podman.sock}
# The host name the runner serves under (`serve --host`) and puts on its container and image.
wrq_host=${WRQ_RUNNER_HOST:-pve}
oci=org.opencontainers.image
unit=$name.service
# Where Podman's Quadlet reads this account's units: the home of the account that owns the Docker
# socket, found from its storage root; `WRQ_RUNNER_UNIT_DIR` names it when that guess is wrong.
unit_dir() {
    if [ -n "${WRQ_RUNNER_UNIT_DIR:-}" ]; then printf '%s' "$WRQ_RUNNER_UNIT_DIR"; return; fi
    root=$("${docker[@]}" info --format '{{.DockerRootDir}}')
    case $root in
        */.local/share/containers/storage) printf '%s/.config/containers/systemd' "${root%/.local/share/containers/storage}";;
        *) printf 'runner: cannot find the Quadlet directory from %s; set WRQ_RUNNER_UNIT_DIR\n' "$root" >&2; return 1;;
    esac
}
case ${1:?operation required} in
    image)
        tag=${2:?image tag required}
        image="localhost/wrq-runner:$tag"
        . just/scripts/image-version.sh
        commit=$(git rev-parse HEAD)
        [[ "$commit" =~ ^[0-9a-f]{40}$ ]] || { printf 'runner: expected a full Git SHA for HEAD\n' >&2; exit 1; }
        if [ -n "${3:-}" ]; then
            crate_version=$(git show "$commit:Cargo.toml" | awk '/^\[workspace\.package\]/{found=1; next} /^\[/{found=0} found && /^version = / {gsub(/"/, "", $3); print $3; exit}')
            [ -n "$crate_version" ] || { printf 'runner: missing workspace.package.version in Cargo.toml\n' >&2; exit 1; }
            WRQ_IMAGE_VERSION="$crate_version-${commit:0:7}-$3"
        fi
        version=$(image_version "${docker[2]}")
        image_labels "$version" "$tag"
        if "${docker[@]}" image inspect "$image" >/dev/null 2>&1; then
            if recover_image_tag "$image" "$(versioned_tag localhost/wrq-runner "$version")" "$version" "$tag" "$commit"; then exit; fi
            printf 'Image already exists: %s\n' "$image" >&2; exit 1
        fi
        rust_image=$(git show "$commit:just/deps/runner-rust-image")
        docker_image=$(git show "$commit:just/deps/runner-docker-image")
        runtime_image=$(git show "$commit:just/deps/runner-runtime-image")
        build_id="${name}-$(date +%s)-$$"
        cleanup_build() {
            ids=$("${docker[@]}" image ls --all --quiet --filter "label=wrq.runner.build=$build_id")
            for id in $ids; do
                # The listing is only candidates: remove an image only if it says this build's marker itself.
                [ "$("${docker[@]}" image inspect --format '{{index .Config.Labels "wrq.runner.build"}}' "$id")" = "$build_id" ] || continue
                "${docker[@]}" image rm "$id" >/dev/null 2>&1 || true
            done
        }
        trap cleanup_build EXIT
        # Build the same committed tree the executable will identify, not local edits.
        git archive "$commit" | DOCKER_BUILDKIT=0 "${docker[@]}" build --cpu-period 100000 \
            --cpu-quota "$((${WRQ_CI_CPUS:-4} * 100000))" --memory "${WRQ_CI_MEMORY:-8g}" \
            --label "wrq.runner=$name" --build-arg "BUILD_ID=$build_id" \
            "${image_label_args[@]}" --label wrq.component=runner-image --label "wrq.created=$(date -u +%s)000" --label "wrq.pin=$tag" \
            --label "wrq.host=$wrq_host" --label "$oci.description=wrq coordinator and runner for $wrq_host" \
            --label "$oci.revision=$commit" --label "$oci.version=$tag" --label "$oci.created=$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
            --build-arg "WRQ_BUILD_COMMIT=$commit" \
            --build-arg "RUST_IMAGE=$rust_image" --build-arg "DOCKER_IMAGE=$docker_image" \
            --build-arg "RUNTIME_IMAGE=$runtime_image" \
            -t "$image" -f docker/runner.Dockerfile -
        "${docker[@]}" tag "$image" "$(versioned_tag localhost/wrq-runner "$version")"
        # The base image's own `source` label (the Rust project's) must not survive into the runner image.
        labels=$("${docker[@]}" image inspect --format '{{json .Config.Labels}}' "$image")
        case $labels in
            *rust-lang*) printf 'Image %s still carries a rust-lang label: %s\n' "$image" "$labels" >&2; exit 1;;
        esac
        ;;
    up)
        # Refuse a bad secret name before anything is created. Globbing is off while the words are
        # split, so a `*` is a bad name and not the files of the directory.
        set -f
        for secret in ${WRQ_RUNNER_SECRETS:-}; do
            case $secret in
                *[!A-Za-z0-9_.-]*) printf 'runner: not a Podman secret name: %s\n' "$secret" >&2; exit 1;;
            esac
        done
        set +f
        # The `[tla]` identities come from the repo pins, so they never go stale; refuse before
        # anything is created when a pin is missing or the config sets its own.
        config_file=${WRQ_RUNNER_CONFIG:-examples/mgr-host/host.toml}
        identities=$(bash just/scripts/engine-identity.sh)
        [ -f "$config_file" ] || { printf 'runner: host config not found: %s\n' "$config_file" >&2; exit 1; }
        if grep -Eq '^[[:space:]]*(tlx_rev|jar_version)[[:space:]]*=' "$config_file"; then
            printf 'runner: %s sets tlx_rev or jar_version; remove them: runner-up writes them from the pins\n' "$config_file" >&2
            exit 1
        fi
        # A scratch mount belongs to the Quadlet, not the disposable config-copy container.
        # Reject paths that Quadlet's volume syntax cannot represent safely.
        parse_toml_str() {
            local section=$1 key=$2 default=$3
            awk -v sec="$section" -v key="$key" -v def="$default" '
                /^[[:space:]]*\[/ {
                    line = $0; sub(/^[[:space:]]*\[/, "", line); sub(/\].*$/, "", line)
                    in_sec = (line == sec); next
                }
                in_sec && $0 ~ "^[[:space:]]*" key "[[:space:]]*=" {
                    v = $0; sub(/^[^=]*=/, "", v); sub(/[[:space:]]*#.*$/, "", v)
                    gsub(/^[[:space:]]+|[[:space:]]+$/, "", v)
                    if (substr(v, 1, 1) == "\"" && substr(v, length(v), 1) == "\"") {
                        found = 1; val = substr(v, 2, length(v) - 2)
                    } else if (substr(v, 1, 1) == "\x27" && substr(v, length(v), 1) == "\x27") {
                        found = 1; val = substr(v, 2, length(v) - 2)
                    } else {
                        bad = 1
                    }
                }
                END {
                    if (bad) exit 2
                    print (found ? val : def)
                }
            '
        }
        scratch_dir=$(parse_toml_str storage scratch_dir "" < "$config_file") || {
            printf 'runner: storage.scratch_dir cannot be used as a Quadlet volume path\n' >&2; exit 1
        }
        if [ -n "$scratch_dir" ] && { [[ $scratch_dir != /* ]] || [[ $scratch_dir =~ [:%\\\"$'\n'$'\r'] ]]; }; then
            printf 'runner: storage.scratch_dir cannot be used as a Quadlet volume path\n' >&2; exit 1
        fi
        validate_log_dir() {
            local value
            value=$(parse_toml_str logs dir "/dev/shm/wrq") || {
                printf 'runner: logs.dir cannot be used as a Quadlet volume path\n' >&2; return 1
            }
            if [[ $value != /* ]] || [[ $value =~ [:%\$\\\"$'\n'$'\r'] ]]; then
                printf 'runner: logs.dir cannot be used as a Quadlet volume path\n' >&2; return 1
            fi
            printf '%s\n' "$value"
        }
        log_dir=$(validate_log_dir < "$config_file")
        # An attempt retains its original root. Refuse to remove its mount even across restarts;
        # the operator must first finish all attempts and explicitly remove the old config volume.
        if "${docker[@]}" volume inspect "$config" >/dev/null 2>&1; then
            old_config=$("${docker[@]}" run --rm --label wrq.managed=true --label wrq.component=runner \
                --label "wrq.created=$(date -u +%s)000" --label "wrq.runner=$name" \
                --entrypoint cat -v "$config:/etc/wrq:ro" "$image" /etc/wrq/host.toml) || {
                printf 'runner: cannot read existing host config; refusing to change scratch mount\n' >&2; exit 1;
            }
            old_scratch=$(printf '%s' "$old_config" | parse_toml_str storage scratch_dir "") || {
                printf 'runner: invalid existing storage.scratch_dir\n' >&2; exit 1
            }
            if [ -n "$old_scratch" ] && [ "$old_scratch" != "$scratch_dir" ]; then
                printf 'runner: cannot change storage.scratch_dir while the old root may contain attempts; finish all attempts and remove the old config volume first\n' >&2
                exit 1
            fi
            old_logs=$(printf '%s' "$old_config" | validate_log_dir)
            if [ "$old_logs" != "$log_dir" ]; then
                printf 'runner: cannot change logs.dir while the old root may contain attempts; finish all attempts and remove the old config volume first\n' >&2
                exit 1
            fi
        fi
        # The text goes in through the environment: the Mac's awk rejects a newline in a `-v` value.
        host_toml=$(ids="$identities" awk '
            { print }
            /^[[:space:]]*\[tla\][[:space:]]*(#.*)?$/ { print ENVIRON["ids"]; done = 1 }
            END { if (!done) printf "\n[tla]\n%s\n", ENVIRON["ids"] }' "$config_file")
        printf 'runner: engine identities from the pins:\n%s\n' "$identities"
        # A container started by hand would collide with the unit's name: only one the unit made may stay.
        if "${docker[@]}" inspect "$name" >/dev/null 2>&1 && [ "$("${docker[@]}" inspect --format '{{index .Config.Labels "PODMAN_SYSTEMD_UNIT"}}' "$name")" != "$unit" ]; then
            printf 'Container already exists and is not the %s unit: %s (run just runner-down first)\n' "$unit" "$name" >&2; exit 1
        fi
        dir=$(unit_dir)
        created="$(date -u +%s)000"
        "${docker[@]}" volume create --label wrq.managed=true --label wrq.component=runner --label "wrq.created=$created" \
            --label "wrq.runner=$name" "$state" >/dev/null
        "${docker[@]}" volume create --label wrq.managed=true --label wrq.component=runner --label "wrq.created=$created" \
            --label "wrq.runner=$name" "$config" >/dev/null
        "${docker[@]}" run --rm -i --label wrq.managed=true --label wrq.component=runner --label "wrq.created=$created" \
            --label "wrq.runner=$name" --entrypoint sh \
            -v "$config:/etc/wrq" "$image" -c 'cat > /etc/wrq/host.toml' <<< "$host_toml"
        # The image says which commit and tag it was built from, and when; the container repeats it.
        read -r revision built version <<< "$("${docker[@]}" image inspect --format \
            "{{index .Config.Labels \"$oci.revision\"}} {{index .Config.Labels \"$oci.created\"}} {{index .Config.Labels \"$oci.version\"}}" "$image")"
        # The runner is a Quadlet unit, like traefik and forgejo on pve: systemd starts it at boot and
        # restarts it (like traefik's, it needs the account's podman.socket), and stops it with SIGTERM and a grace period.
        # The shared network is a Quadlet network on pve (`exposed.network`), made at boot by
        # `<name>-network.service`: order the unit after it, or a cold boot can start the container first.
        net=
        [ -z "${WRQ_RUNNER_HOST_NAME:-}" ] || net=${WRQ_RUNNER_NETWORK:-exposed}
        lines=("[Unit]" "Description=wrq runner for $wrq_host" "Requires=podman.socket" "After=podman.socket")
        if [ -n "$net" ]; then lines+=("Wants=$net-network.service" "After=$net-network.service"); fi
        # Never give up restarting after a failed start (the default limit is five in ten seconds).
        lines+=("StartLimitIntervalSec=0" "[Container]" "ContainerName=$name" "Image=$image")
        for label in wrq.managed=true wrq.component=runner "wrq.created=$created" "wrq.runner=$name" "wrq.host=$wrq_host" \
            "$oci.title=wrq runner" "$oci.description=wrq coordinator and runner for $wrq_host" \
            "$oci.source=https://github.com/martynovs/wrq" "$oci.revision=$revision" "$oci.version=$version" "$oci.created=$built"; do
            lines+=("Label=\"$label\"")
        done
        # The page is published only when a host name is set; without it the runner joins no shared network.
        if [ -n "$net" ]; then
            host=$WRQ_RUNNER_HOST_NAME router=${WRQ_RUNNER_ROUTER:-wrq}
            rule="Host(\`$host\`)"
            lines+=("Network=$net")
            for label in traefik.enable=true "traefik.docker.network=$net" "traefik.http.routers.$router.rule=$rule" \
                "traefik.http.routers.$router.entrypoints=websecure" "traefik.http.routers.$router.tls=true" \
                "traefik.http.routers.$router.service=$router" "traefik.http.services.$router.loadbalancer.server.port=8080" \
                "traefik.http.routers.$router-http.rule=$rule" "traefik.http.routers.$router-http.entrypoints=http" \
                "traefik.http.routers.$router-http.middlewares=to-https@file"; do
                lines+=("Label=\"$label\"")
            done
        fi
        # Podman secrets the host config names as files (the `[forgejo]` token and registration), each
        # mounted at /run/secrets/<name>, private to the runner. The secret must exist when the unit starts.
        set -f
        for secret in ${WRQ_RUNNER_SECRETS:-}; do
            lines+=("Secret=$secret,type=mount,mode=0600")
        done
        set +f
        [ -z "$scratch_dir" ] || lines+=("Volume=\"$scratch_dir:$scratch_dir\"")
        lines+=("Volume=\"$log_dir:/run/wrq-job-logs\"" "Environment=\"WRQ_JOB_LOG_HOST_DIR=$log_dir\"" "Volume=$socket:/var/run/docker.sock" "Volume=$state:/var/lib/wrq" "Volume=$config:/etc/wrq:ro"
            "Environment=DOCKER_HOST=unix:///var/run/docker.sock" "Environment=WRQ_ROOT=/var/lib/wrq"
            "Environment=WRQ_RUNNER_CONTAINER=$name"
            "Environment=DOCKER_BUILDKIT=0" "Environment=COMPOSE_BAKE=false" "SecurityLabelDisable=true"
            "Volume=/sys/fs/cgroup:/host-cgroup:ro" "Environment=WRQ_CGROUP_ROOT=/host-cgroup"
            "Entrypoint=wrqd" "Exec=serve --config /etc/wrq/host.toml --host $wrq_host" "StopTimeout=300"
            "[Service]" "ExecStartPre=/usr/bin/mkdir -m 700 -p \"$log_dir\"" "Restart=always" "RestartSec=5" "TimeoutStopSec=330" "[Install]" "WantedBy=default.target")
        printf '%s\n' "${lines[@]}" | "${docker[@]}" run --rm -i --label wrq.managed=true --label wrq.component=runner \
            --label "wrq.created=$created" --label "wrq.runner=$name" --entrypoint sh \
            -v "$dir:/units" "$image" -c "cat > /units/$name.container"
        printf 'runner: wrote %s/%s.container\nrunner: on the Podman host, as the account that owns the socket, run systemctl --user daemon-reload\n' "$dir" "$name"
        printf 'runner: for an existing unit, run WRQ_RUNNER_CONTAINER=%q' "$name"
        if [ -n "${WRQ_CI_SOCKET:-}" ]; then printf ' WRQ_CI_SOCKET=%q' "$socket"; fi
        printf ' just runner-restart\nrunner: on first install, run systemctl --user start %s\nrunner: then check it with: just runner-status\nrunner: after enabling storage.scratch_dir, run runner-up again and restart the unit; runner-deploy cannot change mounts\n' "$unit"
        ;;
    deploy)
        # Build this checkout, put the build into the state volume as a new version, and have the running
        # runner switch to it: its jobs keep running. `just runner-image` stays for the first install.
        force= hold_limit=${WRQ_DEPLOY_HOLD_LIMIT_MINUTES-30} hold_reason= reload_verb=reload-version
        deploy_jobs_timeout_secs=${WRQ_DEPLOY_JOBS_TIMEOUT_SECS-5}
        shift
        while [ "$#" -gt 0 ]; do
            case $1 in
                --force) force=yes; shift;;
                --jobs-timeout-secs)
                    deploy_jobs_timeout_secs=${2:-}
                    shift; if [ "$#" -gt 0 ]; then shift; fi;;
                --hold-limit) hold_limit=${2:-}; shift; if [ "$#" -gt 0 ]; then shift; fi;;
                *) printf 'usage: just runner-deploy [--force] [--jobs-timeout-secs SECONDS] [--hold-limit MINUTES]\n' >&2; exit 64;;
            esac
        done
        if ! [[ $deploy_jobs_timeout_secs =~ ^[1-9][0-9]*$ ]]; then
            printf 'runner: jobs timeout must be a positive whole number of seconds\n' >&2
            exit 64
        fi
        if ! [[ $hold_limit =~ ^(0|[1-9][0-9]{0,11})$ ]]; then
            printf 'runner: hold limit must be a non-negative whole number of minutes (up to 12 digits)\n' >&2; exit 64
        fi
        client=${WRQ_BIN:-}
        if [ -z "$client" ]; then if [ -x tmp/wrq ]; then client=tmp/wrq; else client=$(command -v wrq || true); fi; fi
        if [ -z "$client" ] || ! client_version=$("$client" version 2>/dev/null); then
            printf 'runner: no wrq client (WRQ_BIN, tmp/wrq or wrq on PATH); build one: cargo build --release -p wrq-cli && cp target/release/wrq tmp/wrq\n' >&2; exit 1
        fi
        [[ $client_version =~ \(protocol\ ([0-9]+)(,\ build\ .+)?\)$ ]] || { printf 'runner: client did not report its protocol\n' >&2; exit 1; }
        client_protocol=${BASH_REMATCH[1]}
        docker=(docker --context "$(wrq_context "$client")")
        . just/scripts/runner-deploy.sh
        stamp=$(date -u +%Y%m%dT%H%M%SZ)
        image=localhost/wrq-runner:deploy-$stamp
        WRQ_CONTEXT=${docker[2]} bash just/scripts/runner.sh image "deploy-$stamp" "$stamp"
        trap 'deploy_release_hold; "${docker[@]}" image rm "$image" >/dev/null 2>&1 || true' EXIT
        trap 'exit 130' INT
        trap 'exit 143' TERM
        volume_runner=("${docker[@]}" run --rm --label wrq.managed=true --label wrq.component=runner --label "wrq.created=$(date -u +%s)000"
            --label "wrq.runner=$name")
        in_volume=("${volume_runner[@]}" -v "$state:/var/lib/wrq")
        read_volume=("${volume_runner[@]}" -v "$state:/var/lib/wrq:ro")
        deploy_precheck
        if [ -z "$force" ]; then
            reload_verb=deploy-reload
            deploy_drain
        fi
        deploy_check_forgejo
        if [ -z "$force" ]; then
            # The hold can survive a runner fallback while the drain is waiting.
            running=$(deploy_version | jq -r '.runner_version') || running=
            deploy_check_publication "$running"
        fi
        # The version is the crate's, then the time, so it is above the image's and above the last deploy's. It is staged
        # beside `versions/` and moved in at once, so the runner never sees half of one. Its manifest is what its binary says.
        version=$({ cat just/scripts/runner-version-manifest.sh; cat <<'COPY'; } | "${in_volume[@]}" -i --entrypoint sh "$image" -s "$stamp" "$hold_reason" | tail -n 1
set -eu
volume=/var/lib/wrq
built=$(wrq version --long)
version=$(printf '%s\n' "$built" | awk -v stamp="$1" '$1 == "wrq" && $2 ~ /^[0-9]+\.[0-9]+\.[0-9]+-[0-9a-f]+$/ {
    split($2, parts, "-"); if (length(parts[2]) == 7) print parts[1] "-" parts[2] "-" stamp
}')
[ -n "$version" ] || { printf 'runner: built executable did not report a commit\n' >&2; exit 1; }
[ ! -e "$volume/versions/$version" ] || { printf 'runner: version %s is already in the volume\n' "$version" >&2; exit 1; }
incoming=$(mktemp -d "$volume/incoming.XXXXXXXX")
trap 'rmdir "$incoming" 2>/dev/null || rm -rf "$incoming"' EXIT
mkdir -p "$volume/versions"
cp /usr/local/bin/wrq "$incoming/wrq"
cp -r /usr/local/share/wrq/ui "$incoming/ui"
write_manifest wrq "$version" > "$incoming/manifest.toml"
# Use an exclusion understood even by older launchers and services.
if [ -n "$2" ]; then printf 'deploy pending: %s\n' "$2" > "$incoming/failed"; fi
mv -T "$incoming" "$volume/versions/$version"
printf '%s\n' "$version"
COPY
)
        printf 'runner: placed version %s in volume %s\n' "$version" "$state"
        # A version that is not switched to would be checked again by every later reload: take it out again.
        discard() {
            local executables running original="/var/lib/wrq/versions/$version" held="/var/lib/wrq/discarding-$version"
            restore_discard() {
                if ! "${in_volume[@]}" --entrypoint mv "$image" -T "$held" "$original"; then
                    printf 'runner: could not restore version %s; it remains at %s in volume %s; restore it to %s before restarting the runner\n' \
                        "$version" "$held" "$state" "$original" >&2
                    return 1
                fi
            }
            # Rename first so a later switch cannot find the version. An exec already in flight can
            # still race the process scan; eliminating that residual needs a lock shared with the runner.
            "${in_volume[@]}" --entrypoint mv "$image" -T "$original" "$held" || return 1
            # The launcher can have a service child, so inspect all container processes, not only PID 1.
            if ! executables=$("${docker[@]}" exec "$name" sh -c 'for p in /proc/[0-9]*/exe; do readlink "$p" || :; done' 2>/dev/null) || [ -z "$executables" ]; then
                restore_discard || return 1
                printf 'runner: kept version %s: cannot inspect the runner processes\n' "$version" >&2; return 1
            fi
            running=$(deploy_version | jq -r '.runner_version') || running=
            case "$executables:$running" in
                *"$held/"*|*:"$version")
                    restore_discard || return 1
                    printf 'runner: version %s kept: the runner runs this version\n' "$version" >&2; return 1;;
            esac
            "${in_volume[@]}" --entrypoint rm "$image" -rf "$held"
        }
        printf 'runner: image retention preview unavailable until version-switch metadata is recorded\n'
        older_version() {
            # Match the runner's numeric version ordering, but reject unrecognised answers.
            awk -v a="$1" -v b="$version" '
            function norm(s,    n, p) {
                sub(/^v/, "", s)
                n = split(s, p, "-")
                if (n == 2 && length(p[2]) == 7 && p[2] ~ /^[0-9a-f]+$/) return p[1]
                if (n == 3 && length(p[2]) == 7 && p[2] ~ /^[0-9a-f]+$/ && length(p[3]) == 16 && p[3] ~ /^[0-9]+T[0-9]+Z$/) {
                    return p[1] "-" substr(p[3], 1, 8) substr(p[3], 10, 6)
                }
                return s
            }
            BEGIN {
                a = norm(a); b = norm(b)
                if (a !~ /^[0-9]+([.-][0-9]+)*$/ || b !~ /^[0-9]+([.-][0-9]+)*$/) exit 1
                na=split(a,x,/[.-]/); nb=split(b,y,/[.-]/)
                for (i=1; i<=na && i<=nb; i++) { if (x[i]+0 < y[i]+0) exit 0; if (x[i]+0 > y[i]+0) exit 1 }
                exit !(na < nb)
            }'
        }
        # Send once to the very runner we checked. A cut reply may already have started the switch.
        reload_status=0
        if reply=$(deploy_request "$reload_verb" "$version" 2>/dev/null) && reload_status=$(jq -er '.code | numbers' <<< "$reply"); then
            reason=$(jq -r '.error // ("host config reloaded" + (if .switching_to then "; switching to version " + .switching_to else "" end))' <<< "$reply")
        else
            reload_status=69
            reason='reload reply unavailable; watching for the switch'
        fi
        printf 'runner: %s\n' "$reason"
        if [ "$reload_verb" = deploy-reload ] && [ "$reload_status" -eq 64 ]; then
            case $reason in
                'queue hold expired '*|'deploy no longer owns '*|'deploy queue is not drained')
                    # The candidate is still excluded, even if the client disappears here.
                    printf 'runner: retry, increase --hold-limit, or use --force\n' >&2
                    exit 1;;
            esac
        fi
        deploy_wait "$reload_status" "$reason"
        ;;
    restart)
        shift
        . just/scripts/runner-restart.sh
        ;;
    status)
        # Whether the runner would start after a host restart: the unit file is installed with its
        # restart and boot settings, and systemd has loaded it (it started the running container).
        dir=$(unit_dir)
        probe=$("${docker[@]}" inspect --format '{{.Config.Image}} {{index .Config.Labels "PODMAN_SYSTEMD_UNIT"}}' "$name" 2>/dev/null) || probe=
        read -r running_image managed <<< "$probe"
        file=$("${docker[@]}" run --rm --label wrq.managed=true --label wrq.component=runner --label "wrq.created=$(date -u +%s)000" \
            --label "wrq.runner=$name" --entrypoint cat -v "$dir:/units:ro" "${running_image:-$image}" "/units/$name.container" 2>/dev/null) || file=
        ok=yes
        if grep -qx 'Restart=always' <<< "$file" && grep -qx 'WantedBy=default.target' <<< "$file"; then
            printf 'runner: unit file %s/%s.container: present, Restart=always, WantedBy=default.target\n' "$dir" "$name"
        else
            printf 'runner: unit file %s/%s.container: missing or without Restart=always and WantedBy=default.target (run just runner-up)\n' "$dir" "$name"; ok=NO
        fi
        if [ "${managed:-}" = "$unit" ]; then
            printf 'runner: container %s is managed by %s\n' "$name" "$unit"
        elif [ -n "$probe" ]; then
            printf 'runner: container %s was not started by %s (a docker run does not survive a host restart: run just runner-down, just runner-up and start the unit)\n' "$name" "$unit"; ok=NO
        else
            printf 'runner: no container %s: start the unit (systemctl --user restart %s)\n' "$name" "$unit"; ok=NO
        fi
        printf 'runner: would start after a host restart: %s\n' "$ok"
        [ "$ok" = yes ]
        ;;
    down)
        # Only the runner's own container goes, found by its inspected labels, and by its id after that;
        # its state and config volumes stay, and no other volume or container is touched.
        info=$("${docker[@]}" container inspect --format '{{ index .Config.Labels "wrq.runner" }} {{ .Id }} {{ index .Config.Labels "PODMAN_SYSTEMD_UNIT" }}' "$name")
        read -r actual id managed <<< "$info"
        if [ "$actual" != "$name" ] || [ -z "${id:-}" ]; then printf 'Refusing to remove unlabelled runner %s\n' "$name" >&2; exit 1; fi
        # Restart=always would start a stopped unit's container again: the unit is stopped, not the container.
        if [ -n "${managed:-}" ]; then
            printf 'runner: %s is managed by %s; on the Podman host run: systemctl --user stop %s\n' "$name" "$managed" "$managed" >&2; exit 1
        fi
        "${docker[@]}" stop --time -1 "$id"
        "${docker[@]}" rm "$id"
        ;;
    *) printf 'Unknown runner operation: %s\n' "$1" >&2; exit 1;;
esac
