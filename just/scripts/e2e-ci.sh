#!/usr/bin/env bash
# Run one extended group serially. Compare actual passes, not just nextest's exit code.
set -euo pipefail
manifest=just/deps/e2e-tests
scratch=$(mktemp -d tmp/e2e-results.XXXXXXXX)
trap 'rm -rf "$scratch"' EXIT
case "$1" in
    native)
        cargo nextest list --workspace --profile limits --message-format json |
            jq -r '."rust-suites"[].testcases | to_entries[] | select(.value."filter-match".status == "mismatch") | .key' |
            LC_ALL=C sort >"$scratch/excluded"
        diff -u <(awk '{print $2}' "$manifest" | LC_ALL=C sort) "$scratch/excluded"
        echo 'e2e: scenario runs inside the memory test; real GCE is a separate credentialed check, not a CI pass.'
        run=(cargo nextest run --workspace --ignore-default-filter --no-fail-fast)
        ;;
    docker) run=(bash just/scripts/e2e.sh) ;;
    *) exit 64 ;;
esac
awk -v group="$1" '$1 == group {print $2}' "$manifest" | LC_ALL=C sort >"$scratch/expected"
filter=$(awk '{printf "%stest(=%s)", (NR > 1 ? " | " : ""), $0}' "$scratch/expected")
"${run[@]}" --run-ignored all --no-tests fail --no-capture --color never -E "$filter" 2>&1 | tee "$scratch/results"
awk '$1 == "PASS" && $2 == "[" {print $NF}' "$scratch/results" | LC_ALL=C sort >"$scratch/passed"
diff -u "$scratch/expected" "$scratch/passed"
