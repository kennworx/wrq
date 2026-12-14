#!/usr/bin/env bash
# From the repository root, with the Quint version in mise.lock on PATH.
set -euo pipefail
model=models/host-contact/host-contact.qnt
fixtures=crates/wrq-core/tests/fixtures/host-contact
mkdir -p tmp
scratch=$(mktemp -d tmp/host-contact-replay.XXXXXXXX)
trap 'rm -rf "$scratch"' EXIT
for scenario in returns expires restarts restartExpires; do
    case "$scenario" in
        returns|expires) steps=14 ;;
        restartExpires) steps=10 ;;
        *) steps=11 ;;
    esac
    raw="$scratch/$scenario.itf.json"
    timeout 15s quint run "$model" --backend typescript --main replay --init replayInit --step "$scenario" \
        --invariants inv_safety --seed 42 --max-samples 1 --max-steps "$steps" \
        --out-itf="$raw" --verbosity 1
    jq -e --argjson count "$((steps + 1))" '.states | length == $count' "$raw" >/dev/null
    # Drop wall-clock metadata and keep one frame per line for review.
    jq -r 'del(."#meta".timestamp, ."#meta".description) |
        (del(.states) | tojson | rtrimstr("}")) + ",\"states\":[",
        (.states | map(tojson) | join(",\n")), "]}"' "$raw" >"$scratch/$scenario.json"
    if [[ "${1:-}" == --check ]]; then
        if ! diff -u "$fixtures/$scenario.itf.json" "$scratch/$scenario.json"; then
            echo "error: stale host-contact ITF ($scenario); run bash $0" >&2
            exit 1
        fi
    else
        mkdir -p "$fixtures"
        cp "$scratch/$scenario.json" "$fixtures/$scenario.itf.json"
    fi
done
