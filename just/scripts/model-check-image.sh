#!/usr/bin/env bash
# Build the unified TLA+ and Quint model-checking image locally on the target Docker context.
set -euo pipefail
cd "$(dirname "$0")/../.."
jars="${1:-${WRQ_JARS:-$HOME/.local/share/wrq/jars}}"
. just/scripts/wrq-context.sh
docker=(docker --context "$(wrq_context)")
tag="$(cat docker.compose/model-check-image-tag)"
image="ghcr.io/martynovs/wrq-model-check:$tag"
. just/scripts/image-version.sh
version=$(image_version "${docker[2]}")
image_labels "$version" "$tag"
if "${docker[@]}" image inspect "$image" >/dev/null 2>&1; then
    if recover_image_tag "$image" "$(versioned_tag ghcr.io/martynovs/wrq-model-check "$version")" "$version" "$tag"; then exit; fi
    echo "error: $image exists; change model-check-image-tag for a new image revision" >&2
    exit 1
fi
mkdir -p tmp
context="$(mktemp -d "$PWD/tmp/model-check-image-XXXXXX")"
run="wrq-model-check-image-$(date +%s)-$$"
cleanup() {
    status=$?
    rm -rf "$context"
    # Keep only the tagged final image; intermediate labelled images are disposable.
    ids="$("${docker[@]}" image ls --all --quiet --filter "label=wrq.model-check.build=$run")"
    for id in $ids; do
        # The listing is only candidates: remove an image only if it says this build's marker itself.
        [ "$("${docker[@]}" image inspect --format '{{index .Config.Labels "wrq.model-check.build"}}' "$id")" = "$run" ] || continue
        tags="$("${docker[@]}" image inspect --format '{{join .RepoTags " "}}' "$id")"
        case " $tags " in *" $image "*) ;; *) "${docker[@]}" image rm "$id" >/dev/null 2>&1 || true;; esac
    done
    exit "$status"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
trap 'exit 129' HUP
cp Cargo.toml Cargo.lock .wrq.toml "$context/"
mkdir -p "$context/docker" "$context/just/deps"
cp just/deps/tlx.rev just/deps/tlx.repo just/deps/quint.rev just/deps/apalache.version just/deps/apalache.sha256 just/deps/job-image "$context/just/deps/"
cp -R docker/job-image "$context/docker/"
cp -R just/scripts "$context/just/"
cp -R crates docker.compose "$context/"
mkdir "$context/jars"
for jar in tla2tools.jar CommunityModules-deps.jar; do
    if [ ! -f "$jars/$jar" ]; then
        echo "error: missing $jars/$jar; put the jar there, e.g. copy it from another host's image with docker --context <host> run --rm --entrypoint cat ghcr.io/martynovs/wrq-model-check:<tag> /opt/wrq/jars/$jar > $jars/$jar" >&2
        exit 1
    fi
    cp "$jars/$jar" "$context/jars/$jar"
    expected="$(awk -v jar="$jar" '$2 == jar {print $1}' docker.compose/jars.sha256)"
    actual="$(shasum -a 256 "$context/jars/$jar" | awk '{print $1}')"
    if [ "$expected" != "$actual" ]; then
        echo "error: $jar checksum mismatch: expected $expected, actual $actual" >&2
        exit 1
    fi
done
export DOCKER_BUILDKIT=0
"${docker[@]}" build --cpu-period 100000 --cpu-quota "$((${WRQ_CI_CPUS:-4} * 100000))" \
    --memory "${WRQ_CI_MEMORY:-8g}" --label "wrq.model-check.build=$run" \
    "${image_label_args[@]}" --label wrq.component=model-check-image --label "wrq.created=$(date -u +%s)000" --label "wrq.pin=$tag" \
    -t "$image" -f "$context/docker.compose/model-check.Dockerfile" "$context"
"${docker[@]}" tag "$image" "$(versioned_tag ghcr.io/martynovs/wrq-model-check "$version")"
