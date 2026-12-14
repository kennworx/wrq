#!/usr/bin/env bash
set -euo pipefail
if [ "$1" = --context ]; then shift 2; fi
for arg in "$@"; do
    case "$arg" in wrq.dev.run=*) printf '%s\n' "${arg#wrq.dev.run=}" > "$WRQ_DEV_TEST_ROOT/run" ;; esac
done
case "$1" in
    build) exit 0 ;;
    container) [ "$2" = inspect ] && cat "$WRQ_DEV_TEST_ROOT/run" ;;
    run)
        case " $* " in
            *' wrq-preview-browser-'*) exit 125 ;;
            *)
                while [ "$1" != --name ]; do shift; done
                printf '%s\n' "$2" > "$WRQ_DEV_TEST_ROOT/server-running"
                printf '%s\n' fixture-container ;;
        esac ;;
    port) printf '%s\n' '127.0.0.1:34567' ;;
    logs)
        if [ "${WRQ_DEV_TEST_HOLD_LOGS:-}" = 1 ] && [ -f "$WRQ_DEV_TEST_ROOT/ready" ]; then
            printf '%s\n' following > "$WRQ_DEV_TEST_ROOT/following"
            exec sleep 60
        fi
        : > "$WRQ_DEV_TEST_ROOT/ready"
        printf '%s\n' 'state_sizes jobs=1' 'saves=2' 'not 0.0.0.0:8080'
        if [ "${WRQ_DEV_TEST_NO_READY:-}" != 1 ]; then printf '%s\n' '0.0.0.0:8080'; else
            for ((i = 1; i <= 30; i++)); do printf 'startup %s\n' "$i"; done
            exec sleep 60
        fi ;;
    rm)
        if [ -f "$WRQ_DEV_TEST_ROOT/server-running" ]; then
            server=$(cat "$WRQ_DEV_TEST_ROOT/server-running")
            for arg in "$@"; do
                if [ "$arg" = "$server" ]; then
                    rm -f "$WRQ_DEV_TEST_ROOT/server-running"
                    : > "$WRQ_DEV_TEST_ROOT/server-removed"
                fi
            done
        fi ;;
    image) [ "$2" != inspect ] || cat "$WRQ_DEV_TEST_ROOT/run"
        exit 0 ;;
    *) exit 1 ;;
esac
