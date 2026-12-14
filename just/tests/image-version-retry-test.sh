#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/image-retry-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/jars"
touch "$work/jars/tla2tools.jar" "$work/jars/CommunityModules-deps.jar"
cat > "$work/bin/docker" <<'FAKE'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$CALLS"
shift 2
case "$1 $2" in
 'image inspect')
    case "$*" in *":$WRQ_IMAGE_VERSION") [[ -n "${TARGET_ID:-}" ]] || exit 1; echo "$TARGET_ID"; exit 0;; esac
    case "$*" in *'wrq.runner.executable.commit'*) printf 'true %s %s %s %s\n' "${IMAGE_VERSION:-$WRQ_IMAGE_VERSION}" "$CONTENT" "$ARTIFACT_COMMIT" "${PROVENANCE-$ARTIFACT_COMMIT}"; exit 0;; esac
    case "$*" in *'{{json .Config.Labels}}'*) echo '{}'; exit 0;; *'{{.Id}}'*) echo sha256:fixture; exit 0;; *'--format'*) printf 'true %s %s\n' "${IMAGE_VERSION:-$WRQ_IMAGE_VERSION}" "$CONTENT"; exit 0;; esac
    [[ -e "$BUILT" ]];;
 'image ls') exit 0;;
 build*) touch "$BUILT";;
 tag*) if [[ ! -e "$FAILED" ]]; then touch "$FAILED"; exit 1; fi;;
esac
FAKE
cat > "$work/bin/shasum" <<'FAKE'
#!/usr/bin/env bash
case "$*" in *tla2tools.jar*) awk 'NR==1 {print $1}' docker.compose/jars.sha256 ;; *CommunityModules-deps.jar*) awk 'NR==2 {print $1}' docker.compose/jars.sha256 ;; *) exec /usr/bin/shasum "$@" ;; esac
FAKE
printf '%s\n' '#!/usr/bin/env bash' 'printf "%040d\n" "${HEAD_NUM:-1}"' > "$work/bin/git"
chmod +x "$work/bin/"*
export PATH="$work/bin:$PATH" WRQ_IMAGE_VERSION=0.1.0-1 WRQ_CI_DOCKER_CONTEXT=fake
export CALLS="$work/calls" BUILT="$work/built" FAILED="$work/failed"
export ARTIFACT_COMMIT
printf -v ARTIFACT_COMMIT '%040d' 1
for kind in job tla quint runner; do
 rm -f "$BUILT" "$FAILED"; : > "$CALLS"
 case $kind in
 job) source just/deps/job-image; export CONTENT=$tag; cmd=(bash just/scripts/ci-run.sh image);;
 tla) export CONTENT=$(<docker.compose/tla-image-tag); cmd=(bash just/scripts/tla-image.sh "$work/jars");;
 quint) export CONTENT=$(<docker.compose/quint-image-tag); cmd=(bash just/scripts/quint-image.sh);;
 runner) export CONTENT=fixture; cmd=(bash just/scripts/runner.sh image fixture);;
 esac
 if "${cmd[@]}"; then echo "first tag unexpectedly succeeded: $kind" >&2; exit 1; fi
 "${cmd[@]}"
 [[ $(grep -c ' build ' "$CALLS") = 1 ]]
 source_tag="localhost/wrq-$kind:$CONTENT"
 [[ $kind != runner ]] || source_tag=sha256:fixture
 grep -Fq "tag $source_tag localhost/wrq-$kind:$WRQ_IMAGE_VERSION" "$CALLS"
done
: > "$CALLS"
if IMAGE_VERSION=other "${cmd[@]}"; then echo 'accepted an image from another version' >&2; exit 1; fi
if HEAD_NUM=2 "${cmd[@]}"; then echo 'accepted a runner image from another commit' >&2; exit 1; fi
if PROVENANCE= "${cmd[@]}"; then echo 'accepted a legacy runner image without executable provenance' >&2; exit 1; fi
if TARGET_ID=sha256:other "${cmd[@]}"; then echo 'overwrote another version tag' >&2; exit 1; fi
if grep -Eq ' (build|tag) ' "$CALLS"; then echo 'changed an incompatible image' >&2; exit 1; fi
echo 'image-version-retry-test: failed tags retried without rebuilding'
