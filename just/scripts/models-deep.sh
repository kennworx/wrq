#!/usr/bin/env bash
set -euo pipefail
trap 'exit 130' INT
shopt -s nullglob
models=(models/*/*.qnt)
if ((${#models[@]} == 0)); then
    echo 'error: no models found under models/*/*.qnt' >&2
    exit 1
fi
for model in "${models[@]}"; do
    dir=${model%/*}
    name=${model##*/}
    status=0
    file_args=()
    if [[ -f $dir/.wrq.toml ]]; then
        file_args=(-f "$dir/.wrq.toml")
    fi
    ids=$(wrq submit "${file_args[@]}" "model-${name%.qnt}") || status=$?
    while IFS= read -r id; do
        [[ -n $id ]] || continue
        wait_status=0
        wrq wait "$id" || wait_status=$?
        if (( status == 0 )); then status=$wait_status; fi
    done <<< "$ids"
    if (( status != 0 )); then exit "$status"; fi
done
