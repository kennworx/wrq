#!/usr/bin/env bash
# Only resources owned by this CI run. Cache volumes have no run label.
# A listing by label is only a list of candidates, so each one is removed only after its own inspected
# labels say `wrq.ci.run=<this run>`; an object with no such label is never touched.
set -euo pipefail
run="${1:?run id}"
docker=("${WRQ_CI_DOCKER_BIN:-docker}")
[ -z "${WRQ_CI_DOCKER_CONTEXT:-}" ] || docker+=(--context "$WRQ_CI_DOCKER_CONTEXT")
failed=0
# The candidates on stdin, one id per line, that carry this run's label when inspected.
labelled() {
    local id inspected
    while read -r id; do
        [ -n "$id" ] || continue
        inspected="$("${docker[@]}" "$kind" inspect "$id" 2>/dev/null)" || continue
        printf '%s\n' "$inspected" | grep -Eq "^[[:space:]]*\"wrq\.ci\.run\": *\"$run\",?[[:space:]]*\$" || continue
        printf '%s\n' "$id"
    done
}
for kind in container network volume image; do
    args=("$kind" ls --quiet --filter "label=wrq.ci.run=$run")
    [ "$kind" != container ] || args+=(--all)
    [ "$kind" != image ] || args+=(--all)
    list() {
        local listed guards
        listed="$("${docker[@]}" "${args[@]}" | sort -u)" || return
        listed="$(printf '%s\n' "$listed" | labelled)"
        if [ "$kind" = container ] && [ -n "${WRQ_CI_GUARD:-}" ]; then
            guards="$("${docker[@]}" "${args[@]}" --filter label=wrq.ci.guard=true | sort -u)" || return
            comm -23 <(printf '%s\n' "$listed") <(printf '%s\n' "$guards")
        else
            printf '%s\n' "$listed"
        fi
    }
    ids="$(list)"
    [ -n "$ids" ] || continue
    tries=0
    while [ -n "$ids" ]; do
        if [ "$kind" = container ] || [ "$kind" = image ]; then
            "${docker[@]}" "$kind" rm --force $ids >/dev/null 2>&1 || true
        else
            "${docker[@]}" "$kind" rm $ids >/dev/null 2>&1 || true
        fi
        left="$(list)"
        if [ "$left" = "$ids" ]; then
            # The daemon may not have let go yet of what a container removed just before held (a network):
            # try again a few times before calling it left.
            tries=$((tries + 1))
            if [ "$tries" -ge 3 ]; then
                echo "error: CI cleanup left $kind resources: $left" >&2
                failed=1
                break
            fi
            sleep 1
        fi
        # Parent image layers can be removed only after their children.
        ids="$left"
    done
done
exit "$failed"
