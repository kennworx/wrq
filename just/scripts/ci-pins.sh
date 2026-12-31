#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
# The pin lists all image inputs; its own tag is deliberately not hashed.
source just/deps/job-image
job_image_tag() {
    local hash
    hash=$(shasum -a 256 $inputs | shasum -a 256)
    printf '%s-%s\n' "$(cat just/deps/mise.version)" "${hash:0:12}"
}
case "${1:-}" in
    --job-image-tag) job_image_tag; exit ;;
    --update-job-image-tag)
        derived=$(job_image_tag)
        awk -v tag="$derived" '/^tag=/ { print "tag=" tag; next } { print }' just/deps/job-image > just/deps/job-image.new
        mv just/deps/job-image.new just/deps/job-image
        exit ;;
esac
derived=$(job_image_tag)
[[ "$tag" = "$derived" ]] || { echo "error: just/deps/job-image expected $derived, found $tag; run bash just/scripts/ci-pins.sh --update-job-image-tag"; exit 1; }
if [[ -f .wrq.toml ]]; then
    awk '
        /^\[jobs\.[^]]+\]/ { job = $0; sub(/^\[jobs\./, "", job); sub(/\].*/, "", job) }
        /^[[:space:]]*env[[:space:]]*=/ && /CI_TAG/ {
            value = $0; sub(/^.*CI_TAG[[:space:]]*=[[:space:]]*"/, "", value); sub(/".*/, "", value)
            if (value != "wrq-job:current") {
                print "error: .wrq.toml job " job " names " value "; expected wrq-job:current"; exit 1
            }
        }' .wrq.toml
fi
if [[ -f examples/mgr-host/host.toml ]]; then
    awk '
        /^[[:space:]]*job_image[[:space:]]*=/ {
            found = 1
            if ($0 !~ /^[[:space:]]*job_image[[:space:]]*=[[:space:]]*"wrq-job:current"([[:space:]]*(#.*)?)?$/) {
                print "error: examples/mgr-host/host.toml " $0 "; expected wrq-job:current"; exit 1
            }
        }
        END { if (!found) { print "error: examples/mgr-host/host.toml needs job_image = \"wrq-job:current\""; exit 1 } }' examples/mgr-host/host.toml
fi
# Check image declarations as well as explicit references, so another image name
# cannot evade the alias check. Sidecars, if introduced, need their own decision.
for file in .github/workflows/*.yml .github/workflows/*.yaml; do
    [[ -f "$file" ]] || continue
    awk '
        /^[[:space:]]*#/ { next }
        match($0, /image:[[:space:]]*[^,}#]+/) {
            value = substr($0, RSTART + 6, RLENGTH - 6)
            gsub(/^[[:space:]"\047]+|[[:space:]"\047]+$/, "", value)
            if (value != "wrq-job:current") { print "error: " FILENAME " names " value "; expected wrq-job:current"; exit 1 }
        }' "$file"
done
for file in .github/workflows/*.yml .github/workflows/*.yaml .wrq.toml examples/mgr-host/host.toml; do
    [[ -f "$file" ]] || continue
    while IFS= read -r image; do
        [[ "$image" = "$name:current" ]] || { echo "error: $file names $image; expected $name:current"; exit 1; }
    done < <(awk -v name="$name" '
        /^[[:space:]]*#/ { next }
        {
            sub(/#.*/, "")
            pattern = "[[:alnum:]._-]*/?" name "(:[[:alnum:]._-]+)?"
            while (match($0, pattern)) {
                print substr($0, RSTART, RLENGTH)
                $0 = substr($0, RSTART + RLENGTH)
            }
        }' "$file")
done
if [[ "${1:-}" = --host ]]; then
    . just/scripts/wrq-context.sh
    docker=(docker --context "$(wrq_context)")
    if ! "${docker[@]}" info >/dev/null 2>&1; then
        echo 'job image alias check skipped: Docker is unreachable'
    else
        content=$("${docker[@]}" image inspect "localhost/$name:$tag" --format '{{.Id}}' 2>/dev/null || true)
        current=$("${docker[@]}" image inspect "localhost/$name:current" --format '{{.Id}}' 2>/dev/null || true)
        if [[ -z "$content" && -z "$current" ]]; then
            echo 'job image alias check skipped: image not built yet'
        elif [[ -z "$content" || "$content" != "$current" ]]; then
            echo "error: localhost/$name:current ($current) differs from localhost/$name:$tag ($content)"; exit 1
        else
            echo "job image alias points to localhost/$name:$tag"
        fi
    fi
    shift
fi
echo "job image pin $tag checked"
