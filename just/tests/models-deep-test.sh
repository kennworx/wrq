#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
check="$PWD/just/scripts/models-deep.sh"
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/models-deep-test.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"
mkdir -p models/counter
: > models/counter/counter.qnt
: > models/counter/.wrq.toml
wrq() {
    printf '%s\n' "$*" >> calls
    case "$*" in
        'submit -f models/counter/.wrq.toml model-counter')
            printf '%s\n' cfg-a
            if [[ ${MODE:-} == partial ]]; then return 69; fi
            printf '%s\n' cfg-b ;;
        'wait cfg-a')
            if [[ ${MODE:-} == cancelled ]]; then return 130; fi
            return 1 ;;
        'wait cfg-b') return 0 ;;
        *) return 2 ;;
    esac
}
export -f wrq
status=0
bash "$check" || status=$?
diff -u <(printf '%s\n' 'submit -f models/counter/.wrq.toml model-counter' 'wait cfg-a' 'wait cfg-b') calls
[ "$status" -eq 1 ]
echo 'models-deep-test: waited for both configurations and returned the first failure'

: > calls
status=0
MODE=partial bash "$check" || status=$?
diff -u <(printf '%s\n' 'submit -f models/counter/.wrq.toml model-counter' 'wait cfg-a') calls
[ "$status" -eq 69 ]
echo 'models-deep-test: waited for the reported ID after a partial submission'

: > calls
status=0
MODE=cancelled bash "$check" || status=$?
diff -u <(printf '%s\n' 'submit -f models/counter/.wrq.toml model-counter' 'wait cfg-a' 'wait cfg-b') calls
[ "$status" -eq 130 ]
echo 'models-deep-test: a cancelled job does not skip remaining configurations'
