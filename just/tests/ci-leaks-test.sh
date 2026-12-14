#!/usr/bin/env bash
# ci-leaks.sh against a fake Docker: it passes when the tests left nothing of the run's, fails naming each object they left (and
# removes it), and never counts an object of another run or one that was there before the tests.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp
work="$(mktemp -d tmp/ci-leaks-test.XXXXXX)"
trap 'rm -rf "$work"' EXIT
export WRQ_CI_RUN=run-1 WRQ_CI_DOCKER_BIN="$PWD/just/tests/ci-output-cases/leaks-docker.sh" LEAKS_STATE="$work/state"
t=$'\t'
# The gate's own container and network, and a gate of another run, are there before the tests.
printf 'container%sc-gate%srun-1-job-1%srun-1\nnetwork%sn-gate%srun-1_default%srun-1\ncontainer%sc-other%sother-job-1%srun-2\n' \
    "$t" "$t" "$t" "$t" "$t" "$t" "$t" "$t" >"$LEAKS_STATE"
bash just/scripts/ci-leaks.sh before >"$work/before.out"
grep -Fq '2 wrq-labelled objects before' "$work/before.out"
bash just/scripts/ci-leaks.sh after >"$work/clean.out"
grep -Fq 'no wrq-labelled object survived' "$work/clean.out"
# The tests leave a container, a network and a volume of their runner, and a gate beside this one makes its own.
printf 'container%sc-1%swrq-abc-acceptance-job-1%srun-1\nnetwork%sn-1%swrq-abc-default%srun-1\nvolume%swrq-abc-scratch%swrq-abc-scratch%srun-1\ncontainer%sc-3%sother-2%srun-3\n' \
    "$t" "$t" "$t" "$t" "$t" "$t" "$t" "$t" "$t" "$t" "$t" "$t" >>"$LEAKS_STATE"
status=0
bash just/scripts/ci-leaks.sh after >"$work/leaks.out" || status=$?
[ "$status" -eq 1 ]
grep -Fxq 'error: container wrq-abc-acceptance-job-1 (c-1) survived the tests' "$work/leaks.out"
grep -Fxq 'error: network wrq-abc-default (n-1) survived the tests' "$work/leaks.out"
grep -Fxq 'error: volume wrq-abc-scratch (wrq-abc-scratch) survived the tests' "$work/leaks.out"
grep -Fxq 'error: 3 wrq-labelled object(s) created during the run survived its tests; removed' "$work/leaks.out"
if grep -Fq -e c-gate -e c-other -e c-3 "$work/leaks.out"; then echo "FAIL: an object of another run or from before the tests was named"; exit 1; fi
# They are removed; the gate's own and the other runs' objects are not touched.
for kept in c-gate n-gate c-other c-3; do
    grep -Fq "$kept" "$LEAKS_STATE" || { echo "FAIL: $kept was removed"; exit 1; }
done
if grep -Eq "^(container${t}c-1|network${t}n-1|volume${t}wrq-abc-scratch)${t}" "$LEAKS_STATE"; then echo "FAIL: a surviving object was not removed"; exit 1; fi
echo 'ci-leaks-test: a run with no survivor passed; one with three survivors failed naming them and removed them'
