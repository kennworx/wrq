#!/usr/bin/env bash
# A fake Docker for ci-leaks-test.sh and e2e-test.sh: LEAKS_STATE holds one `kind<TAB>id<TAB>name<TAB>run` line per object.
set -euo pipefail
forget() { awk -F'\t' -v id="$1" '$2 != id' "$LEAKS_STATE" >"$LEAKS_STATE.next" || true; mv "$LEAKS_STATE.next" "$LEAKS_STATE"; }
if [ "$1" = rm ]; then forget "${*: -1}"; exit 0; fi # docker rm --force --volumes <id>
[ "$1" != info ] || exit 0
if [ "$1 ${2:-}" = 'context inspect' ]; then
    case "$3" in
        production) printf '%s\n' "$E2E_PRODUCTION_ENDPOINT" ;;
        disposable) printf '%s\n' "$E2E_DISPOSABLE_ENDPOINT" ;;
        *) exit 1 ;;
    esac
    exit 0
fi
if [ "$1 ${2:-}" = 'volume create' ]; then # e2e-test.sh: a volume a test creates through the shim, named last
    printf 'volume\t%s\t%s\t%s\n' "${*: -1}" "${*: -1}" "$(printf '%s\n' "$@" | sed -n 's/^wrq\.ci\.run=//p')" >>"$LEAKS_STATE"
    exit 0
fi
kind="$1"; action="$2"; shift 2
case "$action" in
    ls) # every object of the kind, the run's or not: the script must not trust the listing
        awk -F'\t' -v kind="$kind" '$1 == kind { print $2 }' "$LEAKS_STATE" ;;
    inspect)
        for id in "$@"; do
            awk -F'\t' -v kind="$kind" -v id="$id" '$1 == kind && $2 == id { print $2 "\t" $3 "\t" $4 }' "$LEAKS_STATE"
        done | jq -R -s --arg kind "$kind" 'split("\n") | map(select(. != "") | split("\t")) | map(
            {Labels: {"wrq.ci.run": .[2]}} as $l
            | if $kind == "container" then {Id: .[0], Name: ("/" + .[1]), Config: $l}
              elif $kind == "network" then {Id: .[0], Name: .[1]} + $l
              else {Name: .[1]} + $l end)' ;;
    rm) forget "${*: -1}" ;;
esac
