#!/usr/bin/env bash
# `just/scripts/ci-via.sh <recipe> [args…]`: runs clippy, test or gate as a wrq job (`wrq run <recipe> -- args`, the jobs of the root
# `.wrq.toml`). CI never bypasses the queue by itself: when no client works or no coordinator answers, `auto` stops with 69.
# WRQ_CI_VIA picks: `auto` (default) runs the job when the client runs and the coordinator answers within WRQ_CI_PROBE_SECS (default 30),
# `wrq` always wrq without the probe, so a broken wrq is seen; `script` is refused.
# The client is WRQ_BIN, else `wrq` on PATH (the machine's installed one, kept current by `wrq self-update`), else./tmp/wrq, else it is built
# once from this checkout into./tmp/wrq (`cargo build --release -p wrq-cli`, when cargo is on PATH; no build, no client: `auto` stops with 69).
# A client of another protocol than the runner's is never rebuilt: the refusal says to run `wrq self-update`, which WRQ_CI_SELF_UPDATE=1 runs here.
# It is exec'd, so a signal reaches `wrq run`, which cancels its job (exit 130).
set -uo pipefail
cd "$(dirname "$0")/../.." || exit 1
recipe="${1:?recipe}"
shift
via="${WRQ_CI_VIA:-auto}"
probe="${WRQ_CI_PROBE_SECS:-30}"
case "$via" in auto | script | wrq) ;; *) echo "error: WRQ_CI_VIA must be auto, script or wrq, not $via"; exit 1 ;; esac
[[ "$probe" =~ ^[1-9][0-9]*$ ]] || { echo 'error: WRQ_CI_PROBE_SECS must be a positive number of seconds'; exit 1; }

if [ "$via" = script ]; then
    echo "error: $recipe cannot run via script; use WRQ_CI_VIA=auto or wrq"
    exit 64
fi

# `wrq` reaches the coordinator through the runner container on the Docker context of its own config (`wrq config show`: --context,
# WRQ_CONTEXT, ~/.config/wrq/config.toml, then pve): the probe and the job ask the same one. WRQ_CI_DOCKER_CONTEXT is a deprecated alias of WRQ_CONTEXT.
. just/scripts/wrq-context.sh
if [ -z "${WRQ_CONTEXT:-}" ] && [ -n "${WRQ_CI_DOCKER_CONTEXT:-}" ]; then
    echo "ci-via: WRQ_CI_DOCKER_CONTEXT is deprecated; set the context once with: wrq config set context <name>"
fi

bin="${WRQ_BIN:-}"
if [ -z "$bin" ]; then
    bin="$(command -v wrq || true)"
    if [ -z "$bin" ] && [ -x tmp/wrq ]; then bin=tmp/wrq; fi
fi

# bounded <seconds> <output file> <command…>: the command's status, or 124 when it was still running after that long; its output is kept in the file.
bounded() {
    local limit=$(($1 * 10)) out="$2" pid n
    shift 2
    "$@" >"$out" 2>&1 </dev/null &
    pid=$!
    for ((n = 0; n < limit; n++)); do
        kill -0 "$pid" 2>/dev/null || { wait "$pid"; return; }
        sleep 0.1
    done
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    return 124
}

# refuse <what was tried>: CI is not run when wrq cannot be reached; the script is never the way out.
refuse() {
    echo "error: wrq is not answering on $ctx: CI is not run outside the queue; start wrq-runner ($1)"
    exit 69
}

# One short note in the log (not the terminal), saying which way the run goes and why.
note() { echo "ci-via: $*"; }

# build_client: builds the client from this checkout into tmp/wrq (a copy made apart and moved in, so a run beside it never sees half a binary).
# Cargo's own lock serializes builds of one target directory. The build's output goes to the log.
build_client() {
    command -v cargo >/dev/null 2>&1 || return 1
    local target="${CARGO_TARGET_DIR:-target}"
    note "no wrq client; building it from this checkout (cargo build --release -p wrq-cli)"
    mkdir -p tmp
    if cargo build --release -p wrq-cli && cp "$target/release/wrq" "tmp/.wrq.$$" && mv "tmp/.wrq.$$" tmp/wrq; then return 0; fi
    rm -f "tmp/.wrq.$$"
    note "building the wrq client failed"
    return 1
}
if [ -z "$bin" ] && build_client; then bin=tmp/wrq; fi
# The client gets the value as WRQ_CONTEXT, so the probe, the job and any older client (WRQ_BIN) use the very one named here.
ctx="$(wrq_context "$bin")"
export WRQ_CONTEXT="$ctx"

if [ "$via" = wrq ]; then
    [ -n "$bin" ] && "$bin" version >/dev/null 2>&1 || {
        echo "error: WRQ_CI_VIA=wrq but no working wrq client was found (WRQ_BIN, wrq on PATH or tmp/wrq); see just/README.md"
        exit 1
    }
elif [ -z "$bin" ] || ! "$bin" version >/dev/null 2>&1; then
    refuse "no working wrq client (WRQ_BIN, wrq on PATH or tmp/wrq), so no probe"
else
    # What the probe saw decides the message: exit 69 or no answer is "not answering"; the client's own refusal of the coordinator's protocol
    # (exit 64, "protocol mismatch") is a coordinator that answers with another protocol; any other failure shows the command's own output.
    # With WRQ_CI_SELF_UPDATE=1 a mismatch makes the client replace itself with the runner's, and the probe is made once more.
    mkdir -p tmp
    probe_out="tmp/.probe.$$"
    trap 'rm -f "$probe_out"' EXIT
    retries=0 updated=0
    while :; do
        started=$SECONDS
        bounded "$probe" "$probe_out" "$bin" ls
        probe_status=$?
        [ "$probe_status" -ne 0 ] || break
        probe_msg="$(tr '\n' ' ' <"$probe_out" | sed 's/ *$//')"
        if [ "$probe_status" -eq 69 ] || [ "$probe_status" -eq 124 ]; then
            if [ "$retries" -eq 0 ]; then retries=1; continue; fi
            elapsed=$((SECONDS - started))
            if [ "$probe_status" -eq 124 ]; then
                echo "error: probe: ${bin} ls gave no answer within ${probe}s (took ${elapsed}s); CI is not run outside the queue"
                exit 69
            fi
            refuse "probe: ${bin} ls failed within ${probe}s (took ${elapsed}s)"
        elif [ "$probe_status" -eq 64 ] && [[ "$probe_msg" == *"protocol mismatch"* ]]; then
            if [ "$updated" -eq 0 ] && [ "${WRQ_CI_SELF_UPDATE:-}" = 1 ]; then
                updated=1
                note "protocol mismatch: running wrq self-update ($bin)"
                "$bin" self-update </dev/null && continue
            fi
            echo "error: wrq answers on $ctx but speaks another protocol: $probe_msg; redeploy the runner from this checkout (\`just runner-deploy\`, or \`just runner-image\` and \`just runner-up\` for the first move) or use a client of the runner's protocol (WRQ_BIN), which \`wrq self-update\` fetches from the runner (WRQ_CI_SELF_UPDATE=1 runs it here); CI is not run outside the queue"
            exit 64
        fi
        echo "error: ${bin} ls on $ctx failed with exit $probe_status: $probe_msg; CI is not run outside the queue"
        exit "$probe_status"
    done
    rm -f "$probe_out"
fi
note "running $recipe as a wrq job ($bin, Docker context $ctx)"
if [ "$#" -gt 0 ]; then exec "$bin" run "$recipe" -- "$@"; fi
exec "$bin" run "$recipe"
