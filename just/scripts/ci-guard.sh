#!/usr/bin/env bash
# Runs on the daemon before the client can build or launch any recipe resources.
set -euo pipefail
job="$1" run="$2" cleanup="$3"
deadline=$((SECONDS + 600))
completed=0
while [ "$SECONDS" -lt "$deadline" ]; do
    state="$(docker-real inspect --format '{{.State.Status}}' "$job" 2>/dev/null)" || state=missing
    case "$state" in
        running)
            docker-real wait "$job" >/dev/null 2>&1 || true
            completed=1
            break
            ;;
        exited|dead|stopped) completed=1; break ;;
    esac
    sleep 1
done
# A launched job may run longer than the launch window. A missing or unstarted
# job means the client disappeared during launch; clean its partial build too.
# Normal clients collect logs and status before removing this owner themselves.
[ "$completed" -eq 0 ] || sleep 30
bash -c "$cleanup" -- "$run"
