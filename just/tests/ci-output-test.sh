#!/usr/bin/env bash
# Report fixtures ported from ruex origin/main 80a5fb0, exercised without Docker.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp/ci-output-test/logs
count=0
for log in just/tests/ci-output-cases/*.log; do
    base="${log%.log}"
    recipe="${base##*/}"; recipe="${recipe%%.*}"
    status="$(sed -nE 's/^'"$recipe"': FAILED \(exit ([0-9]+)\).*/\1/p' "$base.out")"
    status="${status:-0}"
    cp "$log" "tmp/ci-output-test/logs/ci-$recipe.log"
    just/scripts/ci-report.sh "$recipe" "tmp/ci-output-test/logs/ci-$recipe.log" "$status" 0 \
        | sed -E 's/ in [0-9]+(m[0-9][0-9])?s([ ,]|$)/ in <d>\2/g; s#tmp/ci-output-test/logs/#tmp/#g' \
        >tmp/ci-output-test/actual
    diff -u "$base.out" tmp/ci-output-test/actual
    count=$((count + 1))
done
echo "ci-output-test: $count report cases passed"

# Public recipes must retain every replayed line and filter the actual Docker command.
work="$(pwd)/tmp/ci-output-test"
mkdir -p "$work/bin" "$work/tree/just/deps" "$work/tree/just/scripts" "$work/tree/just/lib" "$work/tree/.git"
mkdir -p "$work/tree/docker/job-image"
cp docker/job.Dockerfile "$work/tree/docker/"
cp docker/job-image/wrq-tools-{install,exec,env} "$work/tree/docker/job-image/"
cp just/deps/job-image just/deps/mise.sha256 just/deps/mise-arm64.sha256 "$work/tree/just/deps/"
cp justfile rust-toolchain.toml .cargo-crap.toml "$work/tree/"
cp just/scripts/*.sh "$work/tree/just/scripts/"
cp just/lib/*.awk "$work/tree/just/lib/"
cp just/*.justfile "$work/tree/just/"
cp just/deps/*.version "$work/tree/just/deps/"
cp just/tests/ci-output-cases/docker.sh "$work/bin/docker"
chmod +x "$work/bin/docker"
# CI commands must also work with the Mac's bundled Bash, without an installation.
ln -sf /bin/bash "$work/bin/bash"
cat >"$work/bin/wrq" <<'FAKE'
#!/usr/bin/env bash
[ "$1" != --context ] || shift 2
case "$1" in
    version) if [ "${2:-}" = --runner ]; then echo 'runner 0.1.0-1 (protocol 5)'; else echo 'wrq 0.1.0-1 (protocol 5)'; fi ;;
    config) printf '%s\n' '{"context":{"value":"fake"},"runner":{"value":"wrq-runner"}}' ;;
    run) cat "$CASE_LOG" ;;
    *) exit 1 ;;
esac
FAKE
chmod +x "$work/bin/wrq"
recipes="$(just --summary | tr ' ' '\n' | sed -n 's/^ci:://p')"
for recipe in $recipes; do
    case "$recipe" in test|clippy|gate|image|pins) ;; *) echo "FAIL $recipe: no public success case"; exit 1 ;; esac
    fixture=test.success
    [ "$recipe" != clippy ] || fixture=clippy.success
    [ "$recipe" != gate ] || fixture=gate.success
    args=()
    : >"$work/calls"
    # CI recipes use a fake wrq job; image and pins use the fake Docker script path.
    via=script
    case "$recipe" in clippy|test|gate) via=wrq ;; esac
    (cd "$work/tree" && env -u WRQ_CI_DEPTH -u GITHUB_ACTIONS -u WRQ_CI_FORBID_SCRIPT \
        WRQ_BIN="$work/bin/wrq" WRQ_CI_VIA="$via" WRQ_CI_DOCKER_CONTEXT=fake WRQ_CI_SLOTS=0 PATH="$work/bin:$PATH" \
        CASE_RECIPE="$recipe" CASE_LOG="${work%/tmp/*}/just/tests/ci-output-cases/$fixture.log" FAKE_CALLS="$work/calls" \
        just ci "$recipe" ${args[@]+"${args[@]}"}) >"$work/public.out" 2>&1
    grep -Eq "^$recipe: passed in [0-9]+s, log tmp/ci-$recipe.log$" "$work/public.out"
    case "$recipe" in
        test|gate) grep -Fq "$recipe tests: passed" "$work/public.out" ;;
        clippy) grep -Fq 'clippy clippy: passed' "$work/public.out" ;;
        image) grep -Fq 'image build: passed' "$work/public.out"; grep -Fq 'image tag: passed' "$work/public.out"
            grep -Fq 'localhost/wrq-job:0.1.0-1' "$work/calls" ;;
        pins) grep -Fq 'pins image: passed' "$work/public.out" ;;
    esac
    if grep -Eq 'Compiling|Checking|Finished|\[step |Successfully built' "$work/public.out"; then
        echo "FAIL $recipe: tool output escaped the report"; exit 1
    fi
    if [ "$recipe" = test ] || [ "$recipe" = clippy ] || [ "$recipe" = gate ]; then
        # The original lines must be preserved exactly in the invocation's log.
        while IFS= read -r line; do grep -Fxq -- "$line" "$work/tree/tmp/ci-$recipe.log"; done <"just/tests/ci-output-cases/$fixture.log"
    fi
done
echo 'ci-output-test: 5 public recipes passed'

cp just/tests/ci-output-cases/cargo.sh "$work/bin/cargo"
chmod +x "$work/bin/cargo"
(cd "$work/tree" && env PATH="$work/bin:$PATH" WRQ_CI_DEPTH=1 \
    CASE_LOG="${work%/tmp/*}/just/tests/ci-output-cases/test.success.log" FAKE_CALLS="$work/cargo-calls" \
    just test -E 'test(selected) & package(wrq-core)') >"$work/filter.out" 2>&1
grep -Fxq 'test(selected) & package(wrq-core)' "$work/cargo-calls"
echo 'ci-output-test: filterset argument preserved'

# Docker transports stdout and stderr separately. Replaying stderr first must
# still leave the nextest Summary and failure inside their step's result marker. The checkout has no
# `target` directory: the entry needs none, since the target directory is the container's own layer.
mkdir -p "$work/entry-bin"
rm -rf "$work/tree/target"
cp just/tests/ci-output-cases/entry-just.sh "$work/entry-bin/just"
chmod +x "$work/entry-bin/just"
status=0
env -u MISE_DATA_DIR PATH="$work/entry-bin:$PATH" CASE_LOG="${work%/tmp/*}/just/tests/ci-output-cases/test.fail-tests-assert.log" \
    bash "$work/tree/just/scripts/ci-entry.sh" test >"$work/entry.stdout" 2>"$work/entry.stderr" || status=$?
[ "$status" -eq 100 ]
cat "$work/entry.stderr" "$work/entry.stdout" >"$work/entry.transport.log"
bash just/scripts/ci-report.sh test "$work/entry.transport.log" 100 0 \
    | sed -E 's/ in [0-9]+(m[0-9][0-9])?s([ ,]|$)/ in <d>\2/g; s#log .*#log tmp/ci-test.log#' >"$work/entry.report"
diff -u just/tests/ci-output-cases/test.fail-tests-assert.out "$work/entry.report"
[ ! -s "$work/entry.stderr" ]
echo 'ci-output-test: entry stream ordering preserves failed tests and Summary'

printf 'parent\nchild\n' >"$work/images"
env PATH="$work/bin:$PATH" WRQ_CI_DOCKER_CONTEXT=fake CASE_RECIPE=cleanup \
    FAKE_CALLS="$work/cleanup-calls" FAKE_IMAGES="$work/images" \
    bash just/scripts/ci-clean.sh example-run >"$work/cleanup.out" 2>&1
[ ! -s "$work/images" ]
echo 'ci-output-test: dependent image layers cleaned'

for runtime in docker podman; do
    printf 'guard\njob\nother-run\nacceptance\n' >"$work/containers"
    env WRQ_CI_DOCKER_BIN="$PWD/just/tests/ci-output-cases/cleanup-docker.sh" WRQ_CI_GUARD=1 \
        CLEANUP_STATE="$work/containers" CLEANUP_RUNTIME="$runtime" \
        bash just/scripts/ci-clean.sh example-run >"$work/cleanup.out" 2>&1
    printf 'guard\nother-run\nacceptance\n' >"$work/expected-containers"
    diff -u "$work/expected-containers" "$work/containers"
done
echo 'ci-output-test: Docker and Podman cleanup preserve the owner and unrelated containers'

# The instrumented gate must enforce the per-test limits, not just report slow tests.
grep -Eq 'run_nextest cargo llvm-cov nextest .*--profile limits([[:space:]]|$)' justfile || {
    echo 'FAIL gate does not select the limits profile'; exit 1;
}

# The real nextest recipe must fail an exit-zero incomplete run, rather than trusting Cargo.
for form in summary warning color complete captured reset zero; do
    case "$form" in
        summary) printf 'Summary [ 42s] 4770/4918 tests run: 4770 passed\n' ;;
        warning) printf 'warning: 148/4918 tests were not run\n' ;;
        color) printf '\033[31mSummary\033[0m [ 42s] 4770/4918 tests run: 4770 passed\n' ;;
        complete) printf 'Summary [ 1s] 10 tests run: 10 passed, 174 skipped\n' ;;
        captured) printf 'captured Summary [ 1s] 4770/4918 tests run: 4770 passed\n' ;;
        reset) printf 'Summary [ 1s] 4770/4918 tests run: 4770 passed\nSummary [ 2s] 4918 tests run: 4918 passed\n' ;;
        zero) printf 'Summary [ 0s] 0 tests run: 0 passed\n' ;;
    esac >"$work/counts.log"
    status=0
    bash just/scripts/nextest-complete.sh "$work/counts.log" >"$work/completeness.out" || status=$?
    want=1
    case "$form" in complete|captured|reset) want=0 ;; esac
    [ "$status" = "$want" ] || { echo "FAIL nextest $form: exit $status, expected $want"; exit 1; }
done
status=0
(. just/scripts/ci-tools.sh; run_nextest cat just/tests/ci-output-cases/gate.fail-tests-unrun.log) >"$work/recipe-unrun.out" || status=$?
[ "$status" -ne 0 ] && grep -Fxq 'error: nextest left 148/4918 tests unrun' "$work/recipe-unrun.out"
echo 'ci-output-test: 8 completeness cases passed'
