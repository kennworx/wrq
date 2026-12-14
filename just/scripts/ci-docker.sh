#!/usr/bin/env bash
# The labelling shim of `just e2e` (just/scripts/e2e.sh puts it first on `PATH` as `docker`): every object a test
# creates carries the run's label, so the run can find and remove what a test left. `WRQ_CI_DOCKER_REAL` is the client
# under it. The gate has no Docker, so no shim; production Docker calls use the normal CLI.
set -euo pipefail
real="${WRQ_CI_DOCKER_REAL:?the Docker client under the shim}"
root="$(cd "${BASH_SOURCE[0]%/*}/../.." && pwd)"
label="wrq.ci.run=${WRQ_CI_RUN:?}"
# Containers, volumes and networks a test creates are the run's: `wrq.component=ci-run`, unless the
# test labels its own as `test` (a later `--label` of a key wins).
created="${WRQ_CI_CREATED:-$(date -u +%s)000}"
case "${1:-}" in
    create|run)
        verb="$1"; shift
        args=()
        for arg in "$@"; do
            [ "$arg" != alpine:3.20 ] || arg=mirror.gcr.io/library/alpine:3.20
            args+=("$arg")
        done
        exec "$real" "$verb" --label wrq.managed=true --label wrq.component=ci-run --label "wrq.created=$created" \
            --label "$label" "${args[@]}"
        ;;
    volume|network)
        if [ "${2:-}" = create ]; then
            kind="$1"; shift 2
            exec "$real" "$kind" create --label wrq.managed=true --label wrq.component=ci-run --label "wrq.created=$created" \
                --label "$label" "$@"
        fi
        ;;
    compose)
        shift
        options=()
        while [ "$#" -gt 0 ]; do
            case "$1" in
                -p|--project-name|--project-directory|-f|--file) options+=("$1" "$2"); shift 2 ;;
                *) break ;;
            esac
        done
        # Discover the services and created resources; add only a small YAML override. It adds the run
        # only: a project created in a CI run is a job's, which the runner has labelled with the wrq labels.
        case "${1:-}" in
            create|up|build|run)
                config="$(mktemp "$root/tmp/ci-compose-XXXXXX.yml")"
                trap 'rm -f "$config"' EXIT
                "$real" compose "${options[@]}" config --format json \
                    | jq --arg run "$WRQ_CI_RUN" --arg created "$created" -r -f "$root/just/lib/ci-labels.jq" >"$config"
                "$real" compose "${options[@]}" -f "$config" "$@"
                exit
                ;;
        esac
        exec "$real" compose "${options[@]}" "$@"
        ;;
esac
exec "$real" "$@"
