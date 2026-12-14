#!/usr/bin/env bash
# `ci-leaks.sh before` lists the containers, networks and volumes labelled `wrq.ci.run=$WRQ_CI_RUN` (the run's own: the
# CI shim labels what a test creates, and the gate's own container and network are among them); `ci-leaks.sh after`, run
# once the tests ended, fails naming every one that was not there before and removes it. A test that cleans up after itself
# leaves none. Only this run's label counts, so a gate running beside this one never shows up here.
set -euo pipefail
cd "${BASH_SOURCE[0]%/*}/../.."
mode="${1:?usage: ci-leaks.sh before|after}"
run="${WRQ_CI_RUN:?}"
docker=("${WRQ_CI_DOCKER_BIN:-docker}")
mkdir -p tmp
before=tmp/ci-leaks-before.txt

# `kind<TAB>id<TAB>name` for each object of the run. A listing is only candidates: each one's inspected labels must say the run.
list() {
    local kind args ids
    for kind in container network volume; do
        args=("$kind" ls --quiet --filter "label=wrq.ci.run=$run")
        [ "$kind" != container ] || args+=(--all)
        ids="$("${docker[@]}" "${args[@]}" | sort -u)"
        [ -n "$ids" ] || continue
        # shellcheck disable=SC2086 # ids are words
        { "${docker[@]}" "$kind" inspect $ids 2>/dev/null || true; } | jq -r --arg kind "$kind" --arg run "$run" '
            .[] | (.Config.Labels // .Labels // {}) as $labels | select($labels["wrq.ci.run"] == $run)
            | [$kind, (.Id // .Name), (.Name | ltrimstr("/"))] | @tsv'
    done | sort
}

case "$mode" in
    before)
        list >"$before"
        echo "$(wc -l <"$before" | tr -d ' ') wrq-labelled objects before the tests"
        ;;
    after)
        [ -f "$before" ] || { echo "error: $before is missing: run 'ci-leaks.sh before' ahead of the tests"; exit 1; }
        left="$(comm -13 "$before" <(list))"
        [ -n "$left" ] || { echo 'no wrq-labelled object survived the tests'; exit 0; }
        while IFS=$'\t' read -r kind id name; do
            echo "error: $kind $name ($id) survived the tests"
            if [ "$kind" = container ]; then "${docker[@]}" rm --force --volumes "$id" >/dev/null 2>&1 || true
            else "${docker[@]}" "$kind" rm "$id" >/dev/null 2>&1 || true; fi
        done <<<"$left"
        echo "error: $(wc -l <<<"$left" | tr -d ' ') wrq-labelled object(s) created during the run survived its tests; removed"
        exit 1
        ;;
    *) echo 'usage: ci-leaks.sh before|after' >&2; exit 2 ;;
esac
