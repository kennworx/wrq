#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/image-version-test-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/jars"
touch "$work/jars/tla2tools.jar" "$work/jars/CommunityModules-deps.jar"
cat > "$work/bin/docker" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$CALLS"
case "$*" in
 *' tag '*)
    target=${!#}; source=${@: -2:1}
    [[ $target != wrq-job:current ]] || target=docker.io/library/wrq-job:current
    [[ $source != localhost/wrq-job:selected ]] || source=$(<"$CALLS.selected")
    case $target in
        localhost/wrq-job:selected) printf '%s' "$source" > "$CALLS.selected" ;;
        docker.io/library/wrq-job:current) printf '%s' "$source" > "$CALLS.short" ;;
    esac ;;
 *' build '*wrq.component=model-check-image*)
    context=${!#}
    for input in .wrq.toml just/deps/job-image docker/job-image/wrq-tools-{install,env} just/scripts/runner-version-{build,manifest}.sh; do
        if ! cmp -s "$input" "$context/$input"; then
            printf 'missing or mismatched staged input: %s\n' "$input" >&2
            exit 1
        fi
    done
    ;;
 *'image inspect --format {{json'*) echo '{}' ;;
 *'image inspect'*) exit 1 ;;
esac
EOF
cat > "$work/bin/shasum" <<'EOF'
#!/usr/bin/env bash
case "$*" in *tla2tools.jar*) awk 'NR==1 {print $1}' docker.compose/jars.sha256 ;; *CommunityModules-deps.jar*) awk 'NR==2 {print $1}' docker.compose/jars.sha256 ;; *) exec /usr/bin/shasum "$@" ;; esac
EOF
printf '%s\n' '#!/usr/bin/env bash' 'printf "%040d\n" 1' > "$work/bin/git"
chmod +x "$work/bin/"*
export PATH="$work/bin:$PATH" CALLS="$work/calls" WRQ_IMAGE_VERSION=0.1.0-1795514291 WRQ_CI_DOCKER_CONTEXT=fake
for kind in runner job model-check; do
 : > "$CALLS"
 case $kind in
 runner) bash just/scripts/runner.sh image fixture; content=fixture; repo="localhost/wrq-runner" ;;
 job) bash just/scripts/ci-run.sh image; source just/deps/job-image; content=$tag; repo="localhost/wrq-job" ;;
 model-check) bash just/scripts/model-check-image.sh "$work/jars"; content=$(<docker.compose/model-check-image-tag); repo="ghcr.io/martynovs/wrq-model-check" ;;
 esac
 grep -Fq -- '--label wrq.managed=true' "$CALLS"
 grep -Fq -- "--label wrq.version=$WRQ_IMAGE_VERSION" "$CALLS"
 grep -Fq -- "--label wrq.image.content=$content" "$CALLS"
 grep -Fq -- "-t $repo:$content" "$CALLS"
 grep -Fq -- "tag $repo:$content $repo:$WRQ_IMAGE_VERSION" "$CALLS"
done
: > "$CALLS"
# Recovery after promotion A wrote the short name in Docker's separate namespace.
docker --context fake tag image-A wrq-job:current
bash just/scripts/ci-run.sh image --promote "$tag"
grep -Fq -- "tag localhost/wrq-job:$tag localhost/wrq-job:selected" "$CALLS"
grep -Fq -- 'tag localhost/wrq-job:selected localhost/wrq-job:current' "$CALLS"
[[ $(<"$CALLS.short") == "localhost/wrq-job:$tag" ]] || { echo 'short FROM still resolves to image A'; exit 1; }
echo 'image-version-build-test: four builds and promotion checked'
