#!/usr/bin/env bash
# Submit the committed tree without publishing a deploy tag or touching a daemon locally.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
cd "$root"
client=${WRQ_BIN:-wrq}
bin=$(command -v "$client") || {
    printf 'runner-image-smoke: wrq client not found: %s\n' "$client" >&2
    exit 1
}
case $bin in /*) ;; *) bin="$PWD/$bin";; esac
commit=$(git rev-parse HEAD)
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || { echo 'runner-image-smoke: expected a full Git SHA' >&2; exit 1; }
rust_image=$(git show "$commit:just/deps/runner-rust-image")
docker_image=$(git show "$commit:just/deps/runner-docker-image")
runtime_image=$(git show "$commit:just/deps/runner-runtime-image")
for pin in "$rust_image" "$docker_image" "$runtime_image"; do
    [[ "$pin" =~ ^[[:alnum:]./_:@-]+@sha256:[0-9a-f]{64}$ ]] || {
        echo 'runner-image-smoke: expected digest-pinned runner base images' >&2
        exit 1
    }
done

mkdir -p tmp
scratch=$(mktemp -d "$PWD/tmp/runner-image-smoke.XXXXXXXX")
trap 'rm -rf "$scratch"' EXIT
# wrq needs a Git inventory. Fill it from the same commit that supplies the byte-for-byte
# archive, rather than checking out through filters or uploading the caller's working tree.
git clone --quiet --shared --no-checkout "$root" "$scratch/tree"
if origin=$(git remote get-url origin 2>/dev/null); then
    git -C "$scratch/tree" remote set-url origin "$origin"
fi
git -C "$scratch/tree" reset --quiet --mixed "$commit"
git archive "$commit" | tar -xf - -C "$scratch/tree"

# Keep submission metadata outside the uploaded build context.
cat > "$scratch/job.toml" <<EOF
[jobs.runner-image-smoke]
kind = "container"
platforms = ["linux/amd64"]
priority = 0
cpus = 4
memory = "8GiB"
timeout = "1h"
compose = "docker.compose/runner-image-smoke.yml"
service = "job"

[jobs.runner-image-smoke.env]
SMOKE_COMMIT = "$commit"
SMOKE_RUST_IMAGE = "$rust_image"
SMOKE_DOCKER_IMAGE = "$docker_image"
SMOKE_RUNTIME_IMAGE = "$runtime_image"
EOF
cd "$scratch/tree"
printf 'Submitting runner image smoke check for %s\n' "$commit" >&2
"$bin" submit -f "$scratch/job.toml" runner-image-smoke
