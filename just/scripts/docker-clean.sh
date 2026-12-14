#!/usr/bin/env bash
# `just docker-clean [--dry-run] [--days N]`: remove wrq-labelled containers, networks and volumes
# that nothing uses and that are older than N days (default 2, by `wrq.created`) on the Docker
# host of the wrq Docker context (`wrq config show`, default pve, as `just ci`; WRQ_CI_DOCKER_CONTEXT is a deprecated alias). See just/README.md, "Cleaning up".
#
# Never removed: an object without `wrq.managed=true` (a listing filter on Podman can return other
# tenants' objects, so each object's own labels are checked, see docker-clean.jq), one without a
# `wrq.created` time, a running container or anything a remaining container uses, any image (the
# runner owns image removal), and runner state (`wrq.component=runner`, `wrq.persistent=true`).
set -euo pipefail
cd "$(dirname "$0")/../.."

dry=0
days=2
usage() { echo 'usage: just docker-clean [--dry-run] [--days N]' >&2; exit 2; }
while [ "$#" -gt 0 ]; do
    case "$1" in
        --dry-run) dry=1; shift ;;
        --days)
            [ "$#" -ge 2 ] && [[ "$2" =~ ^[0-9]+$ ]] || usage
            days="$2"; shift 2 ;;
        *) usage ;;
    esac
done
command -v jq >/dev/null || { echo 'error: docker-clean needs jq' >&2; exit 1; }

. just/scripts/wrq-context.sh
docker=(docker --context "$(wrq_context)")
mkdir -p tmp
work="$(mktemp -d tmp/docker-clean-XXXXXX)"
trap 'rm -rf "$work"' EXIT

# Inspect JSON of the objects of a kind that `ls` lists (an empty array when none).
inspect() {
    local kind="$1" file="$2"; shift 2
    local ids
    ids="$("${docker[@]}" "$kind" ls --quiet "$@" | sort -u)"
    if [ -z "$ids" ]; then echo '[]' >"$file"; return; fi
    # Retry individually when one of a batch vanished: inspect may have returned partial JSON.
    # shellcheck disable=SC2086 # ids are words
    if "${docker[@]}" "$kind" inspect $([ "$kind" != container ] || echo --size) $ids >"$file" 2>"$work/inspect.err"; then
        return
    fi
    local id error
    error="$(<"$work/inspect.err")"
    if [[ "$error" != *"No such $kind"* && "$error" != *"no such $kind"* && "$error" != *"$kind not found"* ]]; then
        printf '%s\n' "$error" >&2
        return 1
    fi
    : >"$work/inspected.json"
    for id in $ids; do
        if "${docker[@]}" "$kind" inspect $([ "$kind" != container ] || echo --size) "$id" >"$work/one.json" 2>"$work/inspect.err"; then
            jq -c '.[]' "$work/one.json" >>"$work/inspected.json"
        else
            error="$(<"$work/inspect.err")"
            if [[ "$error" == *"$id"* ]] && [[ "$error" == *"No such $kind"* || "$error" == *"no such $kind"* || "$error" == *"$kind not found"* ]]; then
                echo "skipped $kind $id: not found" >&2
            else
                printf '%s\n' "$error" >&2
                return 1
            fi
        fi
    done
    jq -s '.' "$work/inspected.json" >"$file"
}
# Every container, whoever's: another tenant's can use a wrq volume, network or image.
inspect container "$work/containers.json" --all
for kind in volume network; do
    inspect "$kind" "$work/$kind"s.json --filter label=wrq.managed=true
done
inspect image "$work/images.json" --all --filter label=wrq.managed=true

# Volume sizes come from `system df`, as an inspect has none; a volume it does not list counts 0.
sizes='{}'
if [ "$(jq length "$work/volumes.json")" -gt 0 ]; then
    sizes="$("${docker[@]}" system df -v --format json | jq -c '
        def bytes: capture("^(?<n>[0-9.]+) ?(?<u>[kKMGT]?B)$")
            | (.n | tonumber) * ({B: 1, kB: 1e3, KB: 1e3, MB: 1e6, GB: 1e9, TB: 1e12}[.u]) | round;
        [(.Volumes // [])[] | {key: .Name, value: (.Size | bytes? // 0)}] | from_entries')" || sizes='{}'
fi

human() {
    awk -v b="$1" 'BEGIN { split("B kB MB GB TB", u, " "); i = 1; while (b >= 1000 && i < 5) { b /= 1000; i++ }
        if (i == 1) printf "%d B", b; else printf "%.1f %s", b, u[i] }'
}

now="$(date -u +%s)000"
source just/deps/job-image
pins="[\"localhost/wrq-tla:$(cat docker.compose/tla-image-tag)\", \"localhost/wrq-quint:$(cat docker.compose/quint-image-tag)\", \"localhost/$name:$tag\"]"
plan="$work/plan.tsv"
jq -n -r -f just/lib/docker-clean.jq \
    --slurpfile containers "$work/containers.json" --slurpfile volumes "$work/volumes.json" \
    --slurpfile networks "$work/networks.json" --slurpfile images "$work/images.json" \
    --argjson sizes "$sizes" --argjson now "$now" --argjson days "$days" --argjson pins "$pins" >"$plan"

if [ "$dry" = 1 ]; then verb='would remove'; else verb=remove; fi
count=0
total=0
failed=0
while IFS=$'\t' read -r action kind id name why component age bytes; do
    detail="$component, ${age}d, $(human "$bytes")"
    if [ "$action" = keep ]; then
        echo "keep $kind $name ($why; $detail)"
    elif [ "$dry" = 1 ] || "${docker[@]}" "$kind" rm "$id" >/dev/null 2>"$work/err" </dev/null; then
        echo "$verb $kind $name ($detail)"
        count=$((count + 1))
        total=$((total + bytes))
    else
        echo "error: could not remove $kind $name: $(tr '\n' ' ' <"$work/err")" >&2
        failed=1
    fi
done <"$plan"

if [ "$dry" = 1 ]; then
    echo "would remove $count objects, would free $total bytes ($(human "$total"))"
else
    echo "removed $count objects, freed $total bytes ($(human "$total"))"
fi
exit "$failed"
