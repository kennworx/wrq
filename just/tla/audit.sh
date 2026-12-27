#!/usr/bin/env bash
# Run ad-hoc TLA+ audit/hunting checks through wrq without editing models/ or tracked .wrq.toml files.
# Usage:
#   just/tla/audit.sh <dir-with-.wrq.toml> [cfg...]
#   just/tla/audit.sh <Spec.tla> <Check.cfg> [wrq tla check options...]
set -euo pipefail
cd "$(dirname "$0")/../.."
command -v wrq >/dev/null || { echo "wrq not found on PATH" >&2; exit 1; }
command -v jq >/dev/null || { echo "jq not found on PATH" >&2; exit 1; }

usage() {
    cat >&2 <<'EOF'
Usage:
  just tla-audit <dir> [cfg...]                           Run a scratch dir that has .wrq.toml
  just tla-audit <Spec.tla> <Check.cfg> [options...]      Run one ad-hoc spec + cfg pair via `wrq tla check`

Options (pair mode, passed through to `wrq tla check`):
  --size <small|medium|big>   Queue size (default: small)
  --engine <tlx|tlc>          Checker engine (default: tlx)
  --extra-file <PATH>         Extra file relative to spec dir (repeatable, e.g. trace.ndjson)
  --env <KEY=VAL>             Environment variable for IOEnv (repeatable, e.g. JSON=trace.ndjson)
  --no-cache                  Bypass wrq cache for a fresh run
EOF
    exit 2
}

[ "$#" -ge 1 ] || usage

report_one() {
    local cfg="$1" id="$2" log="$3" code=0 verdict inv detail
    wrq wait --replay "$id" >"$log" 2>&1 </dev/null || code=$?
    verdict="$(sed -n 's/^wrq: job [0-9a-f]* //p' "$log" | tail -n 1 | sed 's/ (exit [0-9]*)$//')"
    case "$code" in
        0)
            echo "$cfg passed ($id) -> $log"
            return 0
            ;;
        1)
            if grep -q '^Error: Invariant .* is violated\.' "$log"; then
                inv="$(sed -n 's/^Error: Invariant \([^ ]*\) is violated\./\1/p' "$log" | head -n 1)"
                echo "$cfg violated $inv ($id) -> $log"
            else
                echo "$cfg unexpected ($id): ${verdict#unexpected result: } -> $log"
            fi
            return 1
            ;;
        65)
            detail="$(grep -m 1 -E ':[0-9]+:[0-9]+:|Parse Error|Semantic' "$log" || echo "$verdict")"
            echo "$cfg parse error ($id): $detail -> $log"
            return 1
            ;;
        75)
            echo "$cfg paused ($id): $(grep -m 1 'wrq tla resume' "$log" || echo "$verdict") -> $log"
            return 1
            ;;
        *)
            echo "$cfg error ($id): ${verdict:-$(tail -n 1 "$log")} -> $log"
            return 1
            ;;
    esac
}

if [[ "$1" == *.tla ]]; then
    [ "$#" -ge 2 ] || usage
    spec_path="$1"
    cfg_path="$2"
    shift 2
    [ -f "$spec_path" ] || { echo "spec not found: $spec_path" >&2; exit 2; }
    [ -f "$cfg_path" ] || { echo "cfg not found: $cfg_path" >&2; exit 2; }
    dir="$(dirname "$spec_path")"
    cfg_name="$(basename "$cfg_path")"
    log_dir="$dir/logs"
    mkdir -p "$log_dir"
    if ! id="$(wrq tla check "$spec_path" "$cfg_path" "$@" 2>"$log_dir/.submit.err" </dev/null | tail -n 1)"; then
        echo "wrq tla check failed: $(tail -n 3 "$log_dir/.submit.err")" >&2
        exit 2
    fi
    log="$log_dir/${cfg_name%.cfg}.log"
    if report_one "$cfg_name" "$id" "$log"; then
        echo "tla-audit: 1 of 1 configurations passed, logs under $log_dir/"
        exit 0
    else
        echo "tla-audit: 0 of 1 configurations passed, logs under $log_dir/"
        exit 1
    fi
elif [ -d "$1" ]; then
    dir="${1%/}"
    shift
    toml="$dir/.wrq.toml"
    [ -f "$toml" ] || { echo "no .wrq.toml in $dir" >&2; exit 2; }
    job="$(awk '/^[ \t]*\[[ \t]*jobs\.([A-Za-z0-9_-]+)[ \t]*\]/ { sub(/.*\[[ \t]*jobs\./, ""); sub(/[ \t]*\].*/, ""); print; exit }' "$toml")"
    [ -n "$job" ] || { echo "no [jobs.<name>] table in $toml" >&2; exit 2; }
    cfgs=()
    for cfg in "$@"; do
        cfgs+=(--config "$(basename "$cfg")")
    done
    log_dir="$dir/logs"
    mkdir -p "$log_dir"
    sub_json="$log_dir/.submit.json"
    sub_err="$log_dir/.submit.err"
    if ! wrq submit --json -f "$toml" "$job" ${cfgs[@]+"${cfgs[@]}"} >"$sub_json" 2>"$sub_err" </dev/null; then
        echo "wrq submit failed: $(tail -n 3 "$sub_err")" >&2
        exit 2
    fi
    status=0
    total=0
    passed=0
    while IFS=$'\t' read -r id cfg; do
        total=$((total + 1))
        log="$log_dir/${cfg%.cfg}.log"
        if report_one "$cfg" "$id" "$log"; then
            passed=$((passed + 1))
        else
            status=1
        fi
    done < <(jq -r '.[] | "\(.id)\t\(.configuration)"' "$sub_json")
    echo "tla-audit: $passed of $total configurations passed, logs under $log_dir/"
    exit "$status"
else
    usage
fi
