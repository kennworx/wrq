#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
. just/scripts/wrq-context.sh
docker=(docker --context "$(wrq_context)")
tag="$(cat docker.compose/quint-image-tag)"
tla_tag="$(cat docker.compose/tla-image-tag)"
image="localhost/wrq-quint:$tag"
. just/scripts/image-version.sh
version=$(image_version "${docker[2]}")
image_labels "$version" "$tag"
if "${docker[@]}" image inspect "$image" >/dev/null 2>&1; then
    if recover_image_tag "$image" "$(versioned_tag localhost/wrq-quint "$version")" "$version" "$tag"; then exit; fi
    echo "error: $image exists; change quint-image-tag for a new image revision" >&2
    exit 1
fi
export DOCKER_BUILDKIT=0
run="wrq-quint-image-$(date +%s)-$$"
cleanup() {
    status=$?
    ids="$("${docker[@]}" image ls --all --quiet --filter "label=wrq.quint.build=$run")"
    for id in $ids; do
        # The listing is only candidates: remove an image only if it says this build's marker itself.
        [ "$("${docker[@]}" image inspect --format '{{index .Config.Labels "wrq.quint.build"}}' "$id")" = "$run" ] || continue
        tags="$("${docker[@]}" image inspect --format '{{join .RepoTags " "}}' "$id")"
        case " $tags " in *" $image "*) ;; *) "${docker[@]}" image rm "$id" >/dev/null 2>&1 || true;; esac
    done
    exit "$status"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
trap 'exit 129' HUP
"${docker[@]}" build --cpu-period 100000 --cpu-quota "$((${WRQ_CI_CPUS:-4} * 100000))" \
    --memory "${WRQ_CI_MEMORY:-8g}" --label "wrq.quint.build=$run" \
    "${image_label_args[@]}" --label wrq.component=quint-image --label "wrq.created=$(date -u +%s)000" --label "wrq.pin=$tag" --build-arg "TLA_IMAGE=localhost/wrq-tla:$tla_tag" \
    -t "$image" -f docker.compose/quint.Dockerfile .
"${docker[@]}" tag "$image" "$(versioned_tag localhost/wrq-quint "$version")"
