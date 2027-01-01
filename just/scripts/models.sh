#!/usr/bin/env bash
# Shared by the queued models job and the gate. Run from the repository root.
set -euo pipefail
shopt -s nullglob
models=(models/*/*.qnt)
if ((${#models[@]} == 0)); then
    echo 'error: no models found under models/*/*.qnt' >&2
    exit 1
fi
# Quint calls process.exit after printing; Node's writes to a pipe can be lost.
# Redirect to a private regular file so both verdicts and counterexamples survive.
mkdir -p tmp
scratch=$(mktemp -d tmp/models.XXXXXXXX)
trap 'rm -rf "$scratch"' EXIT

check_one() {
    local model=$1
    local run_log=$2
    printf 'Typechecking %s\n' "$model"
    timeout 15s quint typecheck "$model"
    printf 'Simulating %s\n' "$model"
    local name=${model##*/}
    name=${name%.qnt}
    local attempt status
    for attempt in 1 2; do
        status=0
        timeout 15s quint run "$model" --main "${name//-/_}" --backend typescript --invariant inv_safety \
            --max-samples 50 --max-steps 20 --seed 0x1375 >"$run_log" 2>&1 || status=$?
        # Nonzero is not a missing report: keep the counterexample or tool error, never retry it.
        if (( status != 0 )); then
            cat "$run_log"
            return "$status"
        fi
        if grep -Eq '^Trace length statistics: max=[1-9][0-9]*,' "$run_log"; then
            cat "$run_log"
            break
        fi
        if (( attempt == 1 )); then
            printf 'warning: %s: simulation exited 0 with no initialized trace; retrying once\n' "$model" >&2
        else
            printf 'error: simulation produced no initialized trace: %s (exit 0 after retry)\n' "$model" >&2
        fi
        if [[ -s $run_log ]]; then tail -n 12 "$run_log" >&2; else echo '(no Quint output)' >&2; fi
        if (( attempt == 2 )); then return 1; fi
    done
    local traces=0 test_model=$model count
    case "$name" in
        admission) traces=28; test_model=models/admission/traces/admission_traces.qnt ;;
        ci-pool-placement) traces=4 ;;
        elastic-scale-in) traces=6 ;;
        placement-lease) traces=7 ;;
        forge-claim) traces=11 ;;
        forge-registration) traces=34 ;;
        gitlab-registration) traces=14 ;;
        history-refresh) traces=24 ;;
        lend-reclaim) traces=8 ;;
        ledger-ownership) traces=6 ;;
        peer-steal) traces=9 ;;
        pool-load-freeze) traces=1 ;;
        registration-lease) traces=18 ;;
        runner-accept) traces=4 ;;
        switch-migration) traces=6 ;;
        tools-install-lock) traces=5 ;;
        watchdog-readiness) traces=22 ;;
    esac
    if (( traces > 0 )); then
        printf 'Checking directed traces in %s\n' "$model"
        status=0
        timeout 15s quint test "$test_model" --backend typescript >"$run_log" 2>&1 || status=$?
        cat "$run_log"
        if (( status != 0 )); then return "$status"; fi
        count=$(awk '/^[[:space:]]*[0-9]+ passing \(/ { print $1; exit }' "$run_log")
        if (( ${count:-0} < traces )); then
            printf 'error: expected at least %d directed traces: %s\n' "$traces" "$model" >&2
            return 1
        fi
    fi
    printf 'Model passed: %s\n' "$model"
}

# The models job has one CPU of quota, even when nproc sees the whole pool.
# The larger gate sets WRQ_MODELS_JOBS explicitly.
jobs=${WRQ_MODELS_JOBS:-1}
if (( jobs > 4 )); then jobs=4; fi
pids=()
logs=()
active=0
idx=0
for model in "${models[@]}"; do
    out="$scratch/out-$idx.log"
    run_log="$scratch/run-$idx.log"
    logs+=("$out")
    (check_one "$model" "$run_log") >"$out" 2>&1 &
    pids+=($!)
    idx=$((idx + 1))
    active=$((active + 1))
    if (( active >= jobs )); then
        wait -n 2>/dev/null || true
        active=$((active - 1))
    fi
done

overall=0
for i in "${!pids[@]}"; do
    st=0
    wait "${pids[$i]}" || st=$?
    cat "${logs[$i]}"
    if (( st != 0 && overall == 0 )); then overall=$st; fi
done
if (( overall != 0 )); then exit "$overall"; fi

if [[ -d models/host-contact || -d crates/wrq-core/tests/fixtures/host-contact ]]; then
    bash models/host-contact/regenerate.sh --check
fi
