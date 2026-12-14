#!/usr/bin/env bash
# Strict OpenSpec validation of every spec and change, as a step of the gate. It fails when the CLI cannot be found
# (no silent skip) and when nothing was validated; `openspec validate --all` prints no error lines, so each failed
# item's issues are read from its JSON report and printed as `error: <type>/<id> <path>: <message>`.
set -euo pipefail
cd "${BASH_SOURCE[0]%/*}/../.."
command -v openspec >/dev/null || {
    echo 'error: openspec CLI not found; CI installs it from mise.lock, a local gate needs it on PATH'
    exit 1
}
export OPENSPEC_TELEMETRY=0
mkdir -p tmp/openspec-test
report_dir="$(mktemp -d tmp/openspec-test/openspec-validate.XXXXXX)"
status=0
start=$SECONDS
# Keep timeout's signal notices separate from the CLI's stderr, including after kill-grace expiry.
LC_ALL=C timeout -v -k 5s 120s bash -c 'exec openspec validate --all --strict --json 2>"$1"' _ "$report_dir/report.err" \
    >"$report_dir/report.json" 2>"$report_dir/timeout.err" || status=$?
elapsed=$((SECONDS - start))
timed_out=0
grep -Fq 'timeout: sending signal TERM to command' "$report_dir/timeout.err" && timed_out=1
if [ "$timed_out" -eq 1 ] || ! jq -e -s 'length == 1 and (.[0].summary.totals | (.items | type == "number" and . >= 0 and floor == .) and ((.failed // 0) | type == "number" and . >= 0 and floor == .))' "$report_dir/report.json" >/dev/null 2>&1; then
    if [ "$timed_out" -eq 1 ]; then
        echo 'error: openspec validate --all --strict --json timed out after 120s'
        lines=tail
    else
        echo 'error: openspec report is invalid or incomplete'
        lines=head
    fi
    echo "openspec CLI exit status: $status"
    echo "openspec elapsed: ${elapsed}s"
    echo "openspec stdout ($lines 20 lines):"
    if [ -s "$report_dir/report.json" ]; then "$lines" -n 20 "$report_dir/report.json"; else echo '<empty>'; fi
    echo "openspec stderr ($lines 20 lines):"
    if [ -s "$report_dir/report.err" ]; then "$lines" -n 20 "$report_dir/report.err"; else echo '<empty>'; fi
    echo "HOME=${HOME:-<unset>}"
    if [ -n "${HOME:-}" ] && [ -w "$HOME" ]; then echo 'HOME writable: yes'; else echo 'HOME writable: no'; fi
    if [ -r /proc/meminfo ]; then grep -m 1 '^MemAvailable:' /proc/meminfo || true; else echo 'free memory: unavailable'; fi
    echo 'ulimit (first 20 lines):'
    (ulimit -a | head -n 20) || true
    echo "openspec report retained: $report_dir"
    exit 1
fi
jq -r '(.items // [])[] | select(.valid | not) | "error: \(.type)/\(.id) " + (if .issues == [] then "is invalid" else (.issues | map("\(.path): \(.message)") | join("\nerror: ")) end)' "$report_dir/report.json"
total="$(jq '.summary.totals.items' "$report_dir/report.json")"
failed="$(jq -e '.summary.totals.failed // 0' "$report_dir/report.json")"
if [ "$failed" -ne 0 ] || [ "$status" -ne 0 ]; then
    echo "error: openspec validate --all --strict: $failed of $total failed"
    exit 1
fi
[ "$total" -gt 0 ] || { echo 'error: openspec validated no spec and no change'; exit 1; }
rm -rf "$report_dir"
echo "$total specs and changes valid"
