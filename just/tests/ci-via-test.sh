#!/usr/bin/env bash
# `just/scripts/ci-via.sh` runs a CI recipe as a wrq job when the coordinator answers, as WRQ_CI_VIA says; it never falls back to the interim
# script: `auto` stops with 69 when nothing answers, and `script` is refused with 64.
# A fake `wrq` (its `ls` answers, fails or hangs) and a stub `ci-run.sh` stand in for the coordinator and the script; the runs go through
# `ci-quiet.sh`, as `just ci` does, so the log and the terminal are checked too.
set -euo pipefail
cd "$(dirname "$0")/../.."
root="$(pwd)"
work="$root/tmp/ci-via-test"
rm -rf "$work"
mkdir -p "$work/bin" "$work/nobin" "$work/tree/just/scripts" "$work/tree/just/lib" "$work/tree/.git"
cp just/scripts/ci-{via,quiet,step,report}.sh just/scripts/wrq-context.sh "$work/tree/just/scripts/"
cp just/lib/ci-report.awk just/lib/nextest-unrun.awk "$work/tree/just/lib/"
cat >"$work/tree/just/scripts/ci-run.sh" <<'STUB'
#!/usr/bin/env bash
echo "script $*" >>"$VIA_STATE/calls"
echo "[step 1 clippy: started]" >&2
echo "[step 1 clippy: passed in 0s]" >&2
exit "${STUB_EXIT:-0}"
STUB
cat >"$work/bin/wrq" <<'FAKE'
#!/usr/bin/env bash
# version always runs; ls is the coordinator: up (default), down (a connection fault) or hang; run is the job.
# config show --json is the client's own answer: WRQ_CONTEXT, else the config file (FAKE_FILE_CONTEXT), else default.
effective="${WRQ_CONTEXT:-${FAKE_FILE_CONTEXT:-default}}"
case "$1" in
    version) echo 'wrq 0.0.0 (fake)' ;;
    config)
        [ "$2 $3" = 'show --json' ] || exit 64
        printf '{"context":{"value":"%s","source":"fake"},"runner":{"value":"wrq-runner","source":"default"}}\n' "$effective" ;;
    ls)
        # The coordinator is on one Docker context only: a probe that asks another host gets no answer.
        if [ -n "${FAKE_CONTEXT:-}" ] && [ "$effective" != "$FAKE_CONTEXT" ]; then
            echo "wrq: no runner on context $effective" >&2; exit 69
        fi
        case "${FAKE_COORDINATOR:-up}" in
            up) ;;
            down) echo 'wrq: Cannot connect to the Docker daemon' >&2; exit 69 ;;
            hang) exec sleep 30 ;;
            late) sleep 12 ;;
            retry) [ -f "$VIA_STATE/probed" ] || { touch "$VIA_STATE/probed"; exit 69; } ;;
            mismatch) [ -f "$VIA_STATE/updated" ] || { echo 'wrq: protocol mismatch: update the client to protocol 4' >&2; exit 64; } ;;
            broken) echo 'wrq: the runner container is confused' >&2; exit 1 ;;
        esac
        ;;
    self-update)
        # The client replaces itself with the runner's: afterwards a `mismatch` coordinator speaks its protocol.
        echo 'wrq self-update' >>"$VIA_STATE/calls"
        [ "${FAKE_SELF_UPDATE:-ok}" != fail ] || { echo 'wrq: cannot write /usr/local/bin/wrq' >&2; exit 1; }
        touch "$VIA_STATE/updated"
        echo 'wrq 0.0.0 (fake) -> wrq 0.0.1 (fake)' ;;
    run)
        echo "wrq $* context=$effective" >>"$VIA_STATE/calls"
        [ -z "${FAKE_SHOW_BIN:-}" ] || echo "bin $0" >>"$VIA_STATE/calls"
        if [ "${FAKE_COORDINATOR:-up}" = down ]; then echo 'wrq: Cannot connect to the Docker daemon' >&2; exit 69; fi
        echo "[step 1 clippy: started]" >&2
        if [ -n "${FAKE_SLOW:-}" ]; then
            trap 'echo "wrq: cancelled" >>"$VIA_STATE/calls"; exit 130' INT
            touch "$VIA_STATE/running"
            sleep 30 & wait $!
        fi
        echo "job output line"
        echo "wrq: job abc123 passed" >&2
        echo "[step 1 clippy: passed in 0s]" >&2
        exit "${FAKE_EXIT:-0}"
        ;;
esac
FAKE
chmod +x "$work/bin/wrq"
# A fake `cargo` stands for the client's build: it records the call and puts the fake `wrq` where cargo does (CARGO_TARGET_DIR, else target/).
# FAKE_BUILD=fail makes the build fail.
mkdir -p "$work/cargobin"
cat >"$work/cargobin/cargo" <<'FAKECARGO'
#!/usr/bin/env bash
echo "cargo $*" >>"$VIA_STATE/calls"
if [ "${FAKE_BUILD:-ok}" = fail ]; then echo 'error: could not compile wrq-cli' >&2; exit 101; fi
mkdir -p "${CARGO_TARGET_DIR:-target}/release"
cp "$FAKE_WRQ" "${CARGO_TARGET_DIR:-target}/release/wrq"
FAKECARGO
chmod +x "$work/cargobin/cargo"
state="$work/state"
fail() { echo "FAIL via ($case_name): $*"; echo "--- terminal"; cat "$work/out" 2>/dev/null; echo "--- log"; cat "$work/tree/tmp/ci-${recipe:-clippy}.log" 2>/dev/null; echo "--- calls"; cat "$state/calls" 2>/dev/null; exit 1; }
# go <name> <recipe> [env…]: one run through ci-quiet, the way `just ci <recipe>` does; sets $status, $out (terminal) and $log.
go() {
    case_name="$1" recipe="$2"
    shift 2
    rm -rf "$state" "$work/tree/tmp"
    mkdir -p "$state"
    : >"$state/calls"
    [ -z "${TMP_WRQ:-}" ] || { mkdir -p "$work/tree/tmp"; cp "$work/bin/wrq" "$work/tree/tmp/wrq"; }
    status=0
    local args=("$recipe")
    [ "$recipe" != test ] || args+=("${TEST_FILTER:-test(x)}")
    (cd "$work/tree" && exec env -u WRQ_CI_DEPTH -u WRQ_CI_VIA -u WRQ_CI_FORBID_SCRIPT -u WRQ_BIN -u GITHUB_ACTIONS -u CARGO_TARGET_DIR WRQ_CI_PROBE_SECS=2 \
        FAKE_WRQ="$work/bin/wrq" VIA_STATE="$state" PATH="$work/bin:$PATH" "$@" bash just/scripts/ci-quiet.sh "$recipe" bash just/scripts/ci-via.sh "${args[@]}") >"$work/out" 2>&1 || status=$?
    log="$work/tree/tmp/ci-$recipe.log"
}
calls() { cat "$state/calls"; }

# auto: the coordinator answers, so wrq runs the job (the filterset follows --) and the script does not.
go auto-up test
[ "$status" -eq 0 ] || fail "exit $status"
[ "$(calls)" = 'wrq run test -- test(x) context=default' ] || fail 'wrq did not run the test job with the filterset'
grep -Fq 'test clippy: passed' "$work/out" && grep -Fq 'test: passed in' "$work/out" || fail 'the terminal lacks the step result and the invocation result'
grep -Fq 'job output line' "$log" && grep -Fq 'wrq: job abc123 passed' "$log" || fail 'the log lacks the job output and the wrq line'
! grep -Fq 'wrq: job' "$work/out" || fail 'the wrq line reached the terminal'
echo 'ci-via-test: auto runs the recipe as a wrq job when the coordinator answers'

# The Docker context for wrq is the client's own (WRQ_CONTEXT, else the config file, else default); WRQ_CI_DOCKER_CONTEXT is a deprecated alias
# that WRQ_CONTEXT beats, and the log says it is deprecated.
go context gate WRQ_CI_DOCKER_CONTEXT=far
[ "$(calls)" = 'wrq run gate context=far' ] || fail 'wrq did not follow WRQ_CI_DOCKER_CONTEXT'
go context-own gate WRQ_CI_DOCKER_CONTEXT=far WRQ_CONTEXT=mine
[ "$(calls)" = 'wrq run gate context=mine' ] || fail 'WRQ_CONTEXT did not win'
go context-deprecated gate WRQ_CI_DOCKER_CONTEXT=far
grep -Fq 'WRQ_CI_DOCKER_CONTEXT is deprecated; set the context once with: wrq config set context <name>' "$log" || fail 'the log does not say the alias is deprecated'
# The config file's context: neither variable set, and the probe, the job and the refusal all use it.
go file-context gate FAKE_FILE_CONTEXT=filed FAKE_CONTEXT=filed
[ "$status" -eq 0 ] && [ "$(calls)" = 'wrq run gate context=filed' ] || fail 'wrq did not use the config file context'
grep -Fq 'Docker context filed' "$log" || fail 'the log does not name the file context'
go file-context-down gate FAKE_FILE_CONTEXT=filed FAKE_CONTEXT=elsewhere
[ "$status" -eq 69 ] && grep -Fq 'error: wrq is not answering on filed:' "$log" || fail 'the refusal does not name the file context'
echo 'ci-via-test: wrq reaches the CI Docker host'

# The scripts that reach the Docker host without the wrq job path (ci-run.sh for image and pins) take the same context.
grep -Fq '. just/scripts/wrq-context.sh' just/scripts/ci-run.sh || fail 'ci-run.sh does not read the wrq context'
resolved() { (cd "$work/tree" && env -u WRQ_CONTEXT -u WRQ_CI_DOCKER_CONTEXT -u WRQ_BIN PATH="$work/bin:$PATH" "$@" bash -c '. just/scripts/wrq-context.sh; wrq_context'); }
[ "$(resolved FAKE_FILE_CONTEXT=filed)" = filed ] || fail 'wrq_context ignored the config file'
[ "$(resolved FAKE_FILE_CONTEXT=filed WRQ_CI_DOCKER_CONTEXT=far)" = far ] || fail 'the alias did not beat the file'
[ "$(resolved FAKE_FILE_CONTEXT=filed WRQ_CI_DOCKER_CONTEXT=far WRQ_CONTEXT=mine)" = mine ] || fail 'WRQ_CONTEXT did not win'
[ "$(resolved PATH="$work/nobin:/usr/bin:/bin")" = default ] || fail 'no client did not give default'
echo 'ci-via-test: the image script and the others read the same context'

# auto probes the host it then runs on: the coordinator answers on the CI context only, with WRQ_CONTEXT unset (the default setup) or set.
go probe-ctx gate FAKE_CONTEXT=far WRQ_CI_DOCKER_CONTEXT=far
[ "$(calls)" = 'wrq run gate context=far' ] || fail 'auto probed another Docker host than WRQ_CI_DOCKER_CONTEXT'
go probe-own gate FAKE_CONTEXT=mine WRQ_CI_DOCKER_CONTEXT=far WRQ_CONTEXT=mine
[ "$(calls)" = 'wrq run gate context=mine' ] || fail 'auto probed another Docker host than WRQ_CONTEXT'
go probe-other gate FAKE_CONTEXT=elsewhere WRQ_CI_DOCKER_CONTEXT=far
[ "$status" -eq 69 ] && [ -z "$(calls)" ] || fail 'a coordinator on another host than the CI context was used'
echo 'ci-via-test: auto probes the Docker host the job runs on'

# The recipe's exit code is the invocation's.
go exit gate FAKE_EXIT=23
[ "$status" -eq 23 ] && grep -Fq 'gate: FAILED (exit 23)' "$work/out" || fail 'the job exit code was lost'
echo 'ci-via-test: the job exit code is the exit code'

# auto: no answer (a fault, or none within the bound), no client or a failed build: CI is not run. Nothing starts, not even the script.
refused="CI is not run outside the queue; start wrq-runner"
refuses() { # <what the log must name>
    [ "$status" -eq 69 ] || fail "exit $status, not 69"
    [ -z "$(grep -v '^cargo ' "$state/calls")" ] || fail 'something started: neither the script nor a wrq job may'
    if [ "$recipe" = clippy ] || [ "$recipe" = test ]; then
        grep -Fq 'error: wrq is not answering on default: CI is not run outside the queue; start wrq-runner (' "$log" || fail 'the log lacks the refusal'
    else
        grep -Fq "error: wrq is not answering on default: $refused" "$log" || fail 'the log lacks the refusal'
    fi
    grep -Fq "$1" "$log" || fail "the refusal does not name $1"
    grep -Fq 'wrq is not answering on default' "$work/out" || fail 'the terminal lacks the refusal'
}
go auto-down clippy FAKE_COORDINATOR=down
refuses 'wrq ls'
echo 'ci-via-test: auto stops with 69 and starts nothing when the coordinator is down'
go auto-late clippy FAKE_COORDINATOR=late WRQ_CI_PROBE_SECS=
[ "$status" -eq 0 ] && [ "$(calls)" = 'wrq run clippy context=default' ] || fail 'a 12s answer did not pass the default probe'
go auto-retry clippy FAKE_COORDINATOR=retry
[ "$status" -eq 0 ] || fail 'a failed probe was not retried'
before="$SECONDS"
go auto-hang clippy FAKE_COORDINATOR=hang
[ "$status" -eq 69 ] && [ -z "$(calls)" ] || fail 'the hung probe did not stop CI'
grep -Eq 'probe.*no answer within 2s.*took [0-9]+s' "$log" || fail 'the probe limit and elapsed time are missing'
[ "$((SECONDS - before))" -lt 10 ] || fail 'the probe was not bounded'
echo 'ci-via-test: auto stops within the probe bound when nothing answers'
# The coordinator answers with another protocol: not "not answering", and the client's own message is shown. Nothing starts.
go auto-mismatch clippy FAKE_COORDINATOR=mismatch
[ "$status" -eq 64 ] && [ -z "$(calls)" ] || fail "a protocol mismatch exited $status or started something"
grep -Fq 'error: wrq answers on default but speaks another protocol: wrq: protocol mismatch: update the client to protocol 4' "$log" || fail 'the log lacks the protocol refusal'
grep -Fq 'WRQ_BIN' "$log" || fail 'the refusal does not say how to select a matching client'
! grep -Fq 'not answering' "$log" "$work/out" || fail 'a protocol mismatch was called "not answering"'
grep -Fq 'speaks another protocol' "$work/out" || fail 'the terminal lacks the protocol refusal'
grep -Fq 'wrq self-update' "$log" && grep -Fq 'WRQ_CI_SELF_UPDATE=1' "$log" || fail 'the refusal does not offer wrq self-update'
echo 'ci-via-test: auto names a protocol mismatch and starts nothing'
# WRQ_CI_SELF_UPDATE=1: the client of an older protocol is replaced by `wrq self-update`, not built, the log says so, and the job runs.
go mismatch-update clippy FAKE_COORDINATOR=mismatch WRQ_CI_SELF_UPDATE=1 PATH="$work/cargobin:$work/bin:$PATH"
[ "$status" -eq 0 ] && [ "$(calls)" = $'wrq self-update\nwrq run clippy context=default' ] || fail "the mismatched client was not updated, then used (exit $status)"
grep -Fq 'ci-via: protocol mismatch: running wrq self-update' "$log" || fail 'the log does not say the client is updated'
# An update that fails leaves the refusal, with the update's own output.
go mismatch-update-fail clippy FAKE_COORDINATOR=mismatch WRQ_CI_SELF_UPDATE=1 FAKE_SELF_UPDATE=fail
[ "$status" -eq 64 ] && [ "$(calls)" = 'wrq self-update' ] || fail "a failed update exited $status or started the job"
grep -Fq 'cannot write /usr/local/bin/wrq' "$log" && grep -Fq 'speaks another protocol' "$log" || fail 'the log lacks the update failure or the refusal'
echo 'ci-via-test: WRQ_CI_SELF_UPDATE=1 replaces a mismatched client with wrq self-update'
go auto-broken clippy FAKE_COORDINATOR=broken
[ "$status" -eq 1 ] && [ -z "$(calls)" ] || fail "another failure of the probe exited $status or started something"
grep -Fq 'ls on default failed with exit 1: wrq: the runner container is confused' "$log" || fail 'the log lacks the failure output'
! grep -Fq 'not answering' "$log" || fail 'another failure was called "not answering"'
echo 'ci-via-test: auto shows the output of any other probe failure'
go auto-noclient clippy PATH="$work/nobin:/usr/bin:/bin"
refuses 'no working wrq client'
echo 'ci-via-test: auto stops with 69 when there is no wrq client'

# No client and a Rust toolchain: the client is built from the checkout once, into tmp/wrq, then used; a later run reuses it.
# (nobin keeps the fake wrq off PATH; cargobin holds the fake cargo.)
nowrq="$work/cargobin:$work/nobin:/usr/bin:/bin"
go build-first clippy PATH="$nowrq"
[ "$(calls)" = $'cargo build --release -p wrq-cli\nwrq run clippy context=default' ] || fail 'the client was not built, then used'
[ -x "$work/tree/tmp/wrq" ] && grep -Fq 'ci-via: no wrq client; building it' "$log" || fail 'tmp/wrq is missing or the log does not say it was built'
(cd "$work/tree" && env VIA_STATE="$state" WRQ_CI_PROBE_SECS=2 PATH="$nowrq" WRQ_CI_DEPTH=1 bash just/scripts/ci-via.sh clippy >/dev/null 2>&1)
[ "$(grep -c '^cargo ' "$state/calls")" -eq 1 ] || fail 'the second run built the client again'
go build-target clippy PATH="$nowrq" CARGO_TARGET_DIR=elsewhere
[ "$(calls)" = $'cargo build --release -p wrq-cli\nwrq run clippy context=default' ] || fail 'a CARGO_TARGET_DIR build was not used'
echo 'ci-via-test: a missing client is built once into tmp/wrq'

# A failed build, or no cargo: auto stops (the log says why); forced wrq fails; script never builds.
go build-fail clippy PATH="$nowrq" FAKE_BUILD=fail
refuses 'no working wrq client'
grep -Fq 'ci-via: building the wrq client failed' "$log" || fail 'the log does not say the build failed'
go build-fail-wrq clippy PATH="$nowrq" FAKE_BUILD=fail WRQ_CI_VIA=wrq
[ "$status" -eq 1 ] && grep -Fq 'error: WRQ_CI_VIA=wrq but no working wrq client' "$log" || fail 'forced wrq did not fail on a failed build'
go build-script gate PATH="$nowrq" WRQ_CI_VIA=script
[ "$status" -eq 64 ] && [ -z "$(calls)" ] || fail 'WRQ_CI_VIA=script started the client or script'
go build-nocargo clippy PATH="$work/nobin:/usr/bin:/bin"
refuses 'no working wrq client'
echo 'ci-via-test: a failed build or no cargo stops auto; script mode is refused'

# The client is WRQ_BIN, then wrq on PATH (the one installed on the machine), then tmp/wrq; only then a build (above).
cp "$work/bin/wrq" "$work/own-wrq"
go bin clippy PATH="$work/nobin:/usr/bin:/bin" WRQ_BIN="$work/own-wrq"
[ "$(calls)" = 'wrq run clippy context=default' ] || fail 'WRQ_BIN was not used'
TMP_WRQ=1 go tmpwrq clippy PATH="$work/nobin:/usr/bin:/bin"
[ "$(calls)" = 'wrq run clippy context=default' ] || fail 'tmp/wrq was not used'
TMP_WRQ=1 go path-first clippy FAKE_SHOW_BIN=1
[ "$(calls)" = $'wrq run clippy context=default\nbin '"$work/bin/wrq" ] || fail 'wrq on PATH did not come before tmp/wrq'
TMP_WRQ=1 go bin-first clippy FAKE_SHOW_BIN=1 WRQ_BIN="$work/own-wrq"
[ "$(calls)" = $'wrq run clippy context=default\nbin '"$work/own-wrq" ] || fail 'WRQ_BIN did not come before wrq on PATH'
echo 'ci-via-test: the client comes from WRQ_BIN, tmp/wrq or PATH'

# Script mode is refused for each recipe before any client or script runs.
for item in gate test clippy; do
    go script "$item" WRQ_CI_VIA=script
    [ "$status" -eq 64 ] && [ -z "$(calls)" ] || fail "$item script route was not refused"
    grep -Fq "$item cannot run via script" "$log" || fail 'the refusal is missing'
done
echo 'ci-via-test: script mode is refused for all CI recipes'

# Script mode is refused regardless of WRQ_CI_FORBID_SCRIPT; that variable does not affect wrq jobs.
go forbid gate WRQ_CI_VIA=script WRQ_CI_FORBID_SCRIPT=1
[ "$status" -eq 64 ] && [ -z "$(calls)" ] || fail "a forbidden script run exited $status or started something"
grep -Fq 'gate cannot run via script' "$log" || fail 'the log lacks the refusal'
grep -Fq 'bypasses the queue' "$log" && fail 'a refused run claims to run'
go forbid-off gate WRQ_CI_VIA=script WRQ_CI_FORBID_SCRIPT=0
[ "$status" -eq 64 ] && [ -z "$(calls)" ] || fail 'script mode was accepted with WRQ_CI_FORBID_SCRIPT=0'
go forbid-auto clippy WRQ_CI_FORBID_SCRIPT=1
[ "$status" -eq 0 ] && [ "$(calls)" = 'wrq run clippy context=default' ] || fail 'the forbid variable stopped a wrq job'
go forbid-auto-down clippy WRQ_CI_FORBID_SCRIPT=1 FAKE_COORDINATOR=down
refuses 'wrq ls'
echo 'ci-via-test: WRQ_CI_FORBID_SCRIPT=1 refuses the script with 64 and leaves wrq jobs alone'


# wrq: never falls back; a down coordinator or a missing client fails loudly.
go wrq-down clippy WRQ_CI_VIA=wrq FAKE_COORDINATOR=down
[ "$status" -eq 69 ] || fail "forced wrq with the coordinator down exited $status, not 69"
! grep -Fq script "$state/calls" || fail 'forced wrq fell back to the script'
grep -Fq 'Cannot connect' "$log" || fail 'the failure is not in the log'
go wrq-noclient clippy WRQ_CI_VIA=wrq PATH="$work/nobin:/usr/bin:/bin"
[ "$status" -eq 1 ] && [ -z "$(calls)" ] || fail 'forced wrq without a client did not fail'
grep -Fq 'error: WRQ_CI_VIA=wrq but no working wrq client' "$log" || fail 'no client error'
echo 'ci-via-test: wrq never falls back and fails loudly'

# A wrong setting is refused.
go bad-via clippy WRQ_CI_VIA=maybe
[ "$status" -eq 1 ] && grep -Fq 'WRQ_CI_VIA must be auto, script or wrq' "$log" || fail 'a wrong WRQ_CI_VIA was accepted'
echo 'ci-via-test: a wrong WRQ_CI_VIA is refused'

# Interrupt: reaches `wrq run`, which cancels its job and exits 130.
rm -rf "$state" "$work/tree/tmp"
mkdir -p "$state"
: >"$state/calls"
case_name=interrupt recipe=clippy
set -m
(cd "$work/tree" && exec env -u WRQ_CI_DEPTH -u WRQ_CI_VIA -u WRQ_CI_FORBID_SCRIPT -u WRQ_BIN -u GITHUB_ACTIONS VIA_STATE="$state" FAKE_SLOW=1 \
    PATH="$work/bin:$PATH" bash just/scripts/ci-quiet.sh clippy bash just/scripts/ci-via.sh clippy) >"$work/out" 2>&1 &
pid=$!
set +m
for ((n = 0; n < 200; n++)); do [ ! -f "$state/running" ] || break; sleep 0.05; done
[ -f "$state/running" ] || fail 'the job never started'
kill -s INT -- "-$pid"
status=0
wait "$pid" || status=$?
[ "$status" -eq 130 ] && grep -Fq 'wrq: cancelled' "$state/calls" || fail "an interrupt did not cancel the job (exit $status)"
grep -Fq 'clippy: FAILED (exit 130)' "$work/out" || fail 'the interrupt is not reported'
echo 'ci-via-test: an interrupt cancels the wrq job'

# The public recipes use it; image and pins stay on the script.
for recipe in gate test clippy; do grep -Fq "bash just/scripts/ci-via.sh $recipe" just/ci.justfile || fail "just ci $recipe does not use ci-via.sh"; done
for recipe in image pins; do grep -Fq "bash just/scripts/ci-run.sh $recipe" just/ci.justfile || fail "just ci $recipe left the script"; done
echo 'ci-via-test: just ci gate, test and clippy go through ci-via.sh'
