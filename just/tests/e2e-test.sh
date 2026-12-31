#!/usr/bin/env bash
# e2e.sh against a fake Docker and a fake cargo: it runs nextest's e2e profile on the local context with no
# DOCKER_HOST and the labelling shim first on PATH, passes when the tests leave nothing, fails naming and removing what a
# test left, and keeps the tests' own exit code.
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp
work="$(mktemp -d tmp/e2e-test.XXXXXX)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin"
cp just/tests/ci-output-cases/leaks-docker.sh "$work/bin/docker"
cat >"$work/bin/cargo" <<'CARGO'
#!/usr/bin/env bash
printf '%s\n' "$*" "${DOCKER_HOST-unset}" "${DOCKER_CONTEXT-}" "${WRQ_CONTAINER_SOCKET-unset}" >"$E2E_CALLS"
[ -z "${E2E_LEAK:-}" ] || docker volume create "$E2E_LEAK" >/dev/null
exit "${E2E_EXIT:-0}"
CARGO
chmod +x "$work/bin/docker" "$work/bin/cargo"
export PATH="$PWD/$work/bin:$PATH" LEAKS_STATE="$work/state" E2E_CALLS="$work/calls" DOCKER_HOST=tcp://production.invalid:2375 WRQ_CONTEXT=production
: >"$LEAKS_STATE"
WRQ_TEST_DOCKER_CONTEXT=production bash just/scripts/e2e.sh >"$work/refused.out"
grep -q 'skip:.*WRQ_TEST_DOCKER_CONTEXT' "$work/refused.out"
[ ! -e "$E2E_CALLS" ] || { echo 'FAIL: production context was used'; exit 1; }
if WRQ_E2E_ARCHIVE="$work/tests.tar.zst" WRQ_TEST_DOCKER_CONTEXT=production bash just/scripts/e2e.sh >"$work/skipped-archive.out"; then
    echo 'FAIL: a skipped VM proof returned success' >&2
    exit 1
fi
unset WRQ_TEST_DOCKER_CONTEXT
bash just/scripts/e2e.sh >"$work/refused.out"
grep -q 'skip:.*WRQ_TEST_DOCKER_CONTEXT' "$work/refused.out"
[ ! -e "$E2E_CALLS" ] || { echo 'FAIL: unnamed context was used'; exit 1; }
export WRQ_TEST_DOCKER_CONTEXT=disposable
mkdir -p "$work/sockets"
touch "$work/sockets/production.sock"
ln -s production.sock "$work/sockets/alias.sock"
export E2E_PRODUCTION_ENDPOINT="unix://$PWD/$work/sockets/production.sock"
export E2E_DISPOSABLE_ENDPOINT="unix://$PWD/$work/sockets/alias.sock"
bash just/scripts/e2e.sh >"$work/refused.out"
grep -q 'skip:.*disposable.*production' "$work/refused.out"
[ ! -e "$E2E_CALLS" ] || { echo 'FAIL: production endpoint alias was used'; exit 1; }
export E2E_PRODUCTION_ENDPOINT='ssh://operator@PRODUCTION:22'
export E2E_DISPOSABLE_ENDPOINT='ssh://other@production'
bash just/scripts/e2e.sh >"$work/refused.out"
grep -q 'skip:.*disposable.*production' "$work/refused.out"
[ ! -e "$E2E_CALLS" ] || { echo 'FAIL: production SSH endpoint was used'; exit 1; }
export E2E_PRODUCTION_ENDPOINT='tcp://PRODUCTION:2375'
export E2E_DISPOSABLE_ENDPOINT='tcp://production.'
bash just/scripts/e2e.sh >"$work/refused.out"
grep -q 'skip:.*disposable.*production' "$work/refused.out"
[ ! -e "$E2E_CALLS" ] || { echo 'FAIL: production TCP endpoint was used'; exit 1; }
export E2E_DISPOSABLE_ENDPOINT='unknown://endpoint'
bash just/scripts/e2e.sh >"$work/refused.out"
grep -q 'skip:.*disposable.*production' "$work/refused.out"
[ ! -e "$E2E_CALLS" ] || { echo 'FAIL: unknown endpoint was used'; exit 1; }
export WRQ_CI_SOCKET="$PWD/$work/sockets/production.sock"
export E2E_DISPOSABLE_ENDPOINT="unix://$PWD/$work/sockets/alias.sock"
bash just/scripts/e2e.sh >"$work/refused.out"
grep -q 'skip:.*disposable.*production' "$work/refused.out"
[ ! -e "$E2E_CALLS" ] || { echo 'FAIL: runner socket alias was used'; exit 1; }
export WRQ_CONTAINER_SOCKET="$WRQ_CI_SOCKET"
export E2E_DISPOSABLE_ENDPOINT='ssh://other@disposable'
bash just/scripts/e2e.sh -E 'test(oom)' >"$work/remote.out"
[ "$(tail -1 "$work/calls")" = "" ] || { echo 'FAIL: remote context kept a local socket'; exit 1; }
export E2E_DISPOSABLE_ENDPOINT='unix:///disposable.sock'
bash just/scripts/e2e.sh -E 'test(oom)' >"$work/clean.out"
diff - "$work/calls" <<'CALLS'
nextest run --workspace --profile e2e --no-fail-fast -E test(oom)
unset
disposable
/disposable.sock
CALLS
WRQ_E2E_CPU_QUOTA=1 bash just/scripts/e2e.sh --run-ignored only >"$work/quota.out"
grep -q -- '--profile e2e-quota --no-fail-fast --run-ignored only' "$work/calls"
status=0
E2E_LEAK=left bash just/scripts/e2e.sh >"$work/leak.out" || status=$?
[ "$status" -eq 1 ] || { echo "FAIL: a test that left a volume gave $status"; exit 1; }
grep -Fxq 'error: volume left (left) survived the tests' "$work/leak.out"
[ ! -s "$LEAKS_STATE" ] || { echo 'FAIL: the volume a test left was not removed'; exit 1; }
status=0
E2E_EXIT=100 bash just/scripts/e2e.sh >"$work/fail.out" || status=$?
[ "$status" -eq 100 ] || { echo "FAIL: failing tests gave $status"; exit 1; }
echo 'e2e-test: the local context without DOCKER_HOST; a left volume failed and was removed; the tests exit code kept'
