#!/usr/bin/env bash
set -euo pipefail
for arg in "$@"; do
    if [[ "$arg" = label\!=* ]] && [ "$CLEANUP_RUNTIME" = docker ]; then exit 1; fi
done
kind="$1"; action="$2"; shift 2
[ "$kind" = container ] || exit 0
case "$action" in
    ls)
        if [[ " $* " = *' label=wrq.ci.guard=true '* ]]; then
            grep -x guard "$CLEANUP_STATE" || true
        elif [[ " $* " = *' label!=wrq.ci.guard '* ]]; then
            grep -x job "$CLEANUP_STATE" || true
        else
            grep -xE 'guard|job' "$CLEANUP_STATE" || true
        fi
        ;;
    inspect)
        # Each container the listing named carries this run's label; `other-run` and the rest are never listed.
        echo '    "wrq.ci.run": "example-run",'
        ;;
    rm)
        for id in "$@"; do
            [ "$id" = --force ] && continue
            grep -vxF "$id" "$CLEANUP_STATE" >"$CLEANUP_STATE.next" || true
            mv "$CLEANUP_STATE.next" "$CLEANUP_STATE"
        done
        ;;
esac
