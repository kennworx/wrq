#!/usr/bin/env bash
# `just e2e [nextest args]`: the e2e set runs only on an explicitly named disposable context,
# never the wrq context. The labelling shim is first on
# `PATH`, so every object a test creates carries this run's `wrq.ci.run`; once the tests end, ci-leaks.sh fails naming what
# they left and removes it. See the book's acceptance checks for opt-in proofs.
set -euo pipefail
cd "$(dirname "$0")/../.."
source just/scripts/wrq-context.sh
production="$(wrq_context)"
skip() {
    echo "skip: $*"
    # A scheduled VM proof must not treat a skipped context as a pass.
    if [[ -n ${WRQ_E2E_ARCHIVE:-} ]]; then exit 1; fi
    exit 0
}
if [ -z "${WRQ_TEST_DOCKER_CONTEXT:-}" ] || [ "$WRQ_TEST_DOCKER_CONTEXT" = "$production" ]; then
    skip "set WRQ_TEST_DOCKER_CONTEXT to a disposable Docker context distinct from $production"
fi
unset DOCKER_HOST
real="$(command -v docker)" || { echo 'error: just e2e needs a local Docker client'; exit 1; }
# This detects equal endpoints, not every possible alias. The person naming the context is still
# responsible for choosing a disposable daemon (SSH names and different sockets can alias it).
selected_endpoint="$(timeout 10 "$real" context inspect "$WRQ_TEST_DOCKER_CONTEXT" --format '{{.Endpoints.docker.Host}}' 2>/dev/null)" || selected_endpoint=''
production_endpoint="$(timeout 10 "$real" context inspect "$production" --format '{{.Endpoints.docker.Host}}' 2>/dev/null)" || production_endpoint=''
runner_socket="${WRQ_CI_SOCKET:-/run/user/1000/podman/podman.sock}"
if ! node just/scripts/e2e-endpoints.ts "$selected_endpoint" "$production_endpoint" "$runner_socket"; then
    skip "disposable context $WRQ_TEST_DOCKER_CONTEXT ($selected_endpoint) matches or cannot be distinguished from production context $production ($production_endpoint) or runner socket $runner_socket"
fi
# Native engine requests do not read DOCKER_CONTEXT. Never let them fall
# back to a different local daemon, even when the CLI uses a remote context.
case "$selected_endpoint" in
    unix:///*) export WRQ_CONTAINER_SOCKET="${selected_endpoint#unix://}" ;;
    *) export WRQ_CONTAINER_SOCKET="" ;;
esac
export DOCKER_CONTEXT="$WRQ_TEST_DOCKER_CONTEXT" WRQ_E2E_DOCKER_READY=1
timeout 10 "$real" info >/dev/null || { echo "error: disposable Docker context $DOCKER_CONTEXT is not answering"; exit 1; }
WRQ_CI_RUN="wrq-e2e-$(date +%s)-$$"
export WRQ_CI_RUN WRQ_CI_DOCKER_REAL="$real"
bin="tmp/$WRQ_CI_RUN/bin"
mkdir -p "$bin"
trap 'rm -rf "tmp/$WRQ_CI_RUN"' EXIT
printf '#!/usr/bin/env bash\nexec bash %q "$@"\n' "$PWD/just/scripts/ci-docker.sh" >"$bin/docker"
chmod +x "$bin/docker"
WRQ_CI_DOCKER_BIN="$real" bash just/scripts/ci-leaks.sh before
tests=0
run=(cargo nextest run --workspace)
if [[ -n ${WRQ_E2E_ARCHIVE:-} ]]; then
    run=(cargo-nextest nextest run --archive-file "$WRQ_E2E_ARCHIVE" --extract-to "$PWD" --extract-overwrite)
fi
profile=e2e
if [[ ${WRQ_E2E_CPU_QUOTA:-} == 1 ]]; then profile=e2e-quota; fi
PATH="$PWD/$bin:$PATH" "${run[@]}" --profile "$profile" --no-fail-fast "$@" || tests=$?
WRQ_CI_DOCKER_BIN="$real" bash just/scripts/ci-leaks.sh after || [ "$tests" -ne 0 ] || tests=1
exit "$tests"
