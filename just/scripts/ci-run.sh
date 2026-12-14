#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
. just/scripts/ci-step.sh
recipe="${1:?recipe}"; shift
case "$recipe" in
    image | pins) ;;
    gate) echo 'error: just/scripts/ci-run.sh is forbidden here: gate cannot run via script'; exit 64 ;;
    test | clippy) echo "error: $recipe cannot run via script; use WRQ_CI_VIA=auto or wrq"; exit 64 ;;
    *) echo "error: unsupported CI recipe $recipe"; exit 64 ;;
esac
# The Docker host is the wrq context: WRQ_CONTEXT, else the deprecated WRQ_CI_DOCKER_CONTEXT, else the client config, else pve.
. just/scripts/wrq-context.sh
export WRQ_CI_DOCKER_CONTEXT="$(wrq_context)"
docker=(docker --context "$WRQ_CI_DOCKER_CONTEXT")
if [ "$recipe" = pins ]; then step image bash just/scripts/ci-pins.sh --host; exit; fi
promote() {
    step tag "${docker[@]}" tag "$1" localhost/wrq-job:selected || return
    step tag "${docker[@]}" tag localhost/wrq-job:selected localhost/wrq-job:current || return
    # Docker resolves the short name in docker.io/library, not localhost.
    step tag "${docker[@]}" tag localhost/wrq-job:selected wrq-job:current
}
mode=${1:-}
if [[ $mode == --promote && $# == 2 && $2 =~ ^[0-9]{4}\.[0-9]{2}\.[0-9]{2}-[0-9a-f]{12}$ ]]; then
    promote "localhost/wrq-job:$2"; exit
fi
if [[ $# -gt 1 || ( -n $mode && $mode != --build-only ) ]]; then
    echo 'error: image accepts --build-only or --promote <content-tag>'; exit 64
fi
bash just/scripts/ci-pins.sh >/dev/null
export DOCKER_BUILDKIT=0
# `wrq.created` is UTC time in Unix milliseconds, as the runner stamps its job resources.
created="$(date -u +%s)000"
export WRQ_CI_CPUS="${WRQ_CI_CPUS:-4}" WRQ_CI_MEMORY="${WRQ_CI_MEMORY:-8g}"
[[ "$WRQ_CI_CPUS" =~ ^[1-9][0-9]*$ ]] || { echo 'error: WRQ_CI_CPUS must be a positive integer'; exit 1; }
# pve's general CPU ids; the image build stays inside them.
export WRQ_CI_CPUSET="${WRQ_CI_CPUSET:-16-31}"
[[ "$WRQ_CI_CPUSET" =~ ^[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*$ ]] || { echo 'error: WRQ_CI_CPUSET must be a CPU list such as 16-31 or 4-7,12'; exit 1; }
source just/deps/job-image
. just/scripts/image-version.sh
version=$(image_version "$WRQ_CI_DOCKER_CONTEXT")
image_labels "$version" "$tag"
image="localhost/$name:$tag"
if "${docker[@]}" image inspect "$image" >/dev/null 2>&1; then
    if recover_image_tag "$image" "$(versioned_tag "localhost/$name" "$version")" "$version" "$tag"; then
        if [[ $mode != --build-only ]]; then promote "$image"; fi
        exit
    fi
    echo "error: $image already exists; content tags are immutable"; exit 1
fi
step build "${docker[@]}" build --platform linux/amd64 --cpu-period 100000 --cpu-quota "$((WRQ_CI_CPUS * 100000))" \
    --cpuset-cpus "$WRQ_CI_CPUSET" --memory "$WRQ_CI_MEMORY" \
    "${image_label_args[@]}" --label wrq.component=ci-image --label "wrq.created=$created" \
    --label "wrq.pin=$tag" --build-arg "MISE_VERSION=$(cat just/deps/mise.version)" \
    --build-arg "MISE_SHA256=$(cat just/deps/mise.sha256)" --build-arg "NODE_VERSION=$(cat just/deps/node.version)" \
    -t "$image" -f docker/job.Dockerfile .
step tag "${docker[@]}" tag "$image" "$(versioned_tag "localhost/$name" "$version")"
if [[ $mode != --build-only ]]; then promote "$image"; fi
