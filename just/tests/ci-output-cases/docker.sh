#!/usr/bin/env bash
# Replay container output while exercising the public CI commands, no daemon needed.
set -euo pipefail
printf '%s\n' "$*" >>"$FAKE_CALLS"
[ "${1:-}" != --context ] || shift 2
case "$1" in
    info) echo amd64 ;;
    image)
        if [ "$2" = inspect ] && [ "${CASE_RECIPE:-}" = image ]; then exit 1; fi
        if [ "${CASE_RECIPE:-}" = cleanup ]; then
            if [ "$2" = ls ]; then cat "$FAKE_IMAGES"; fi
            if [ "$2" = inspect ]; then echo '[{"Config": {"Labels": {'; echo '    "wrq.ci.run": "example-run"'; echo '}}}]'; fi
            if [ "$2" = rm ]; then
                if grep -qx child "$FAKE_IMAGES"; then
                    printf 'parent\n' >"$FAKE_IMAGES"
                    exit 1
                fi
                : >"$FAKE_IMAGES"
            fi
        fi
        ;;
    container)
        if [ "$2" = inspect ]; then
            run="${3%-job}"
            echo "    \"wrq.ci.run\": \"${run%-guard}\","
        fi
        ;;
    volume|network) ;;
    rm|tag) ;;
    build) echo 'Successfully built test-image' ;;
    run|exec) ;;
    logs) cat "$CASE_LOG" ;;
    wait) echo 0 ;;
    compose)
        while [ "$1" != run ]; do shift; done
        echo fake-container-id
        ;;
    *) echo "error: unexpected fake docker call $*"; exit 99 ;;
esac
