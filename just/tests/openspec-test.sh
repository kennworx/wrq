#!/usr/bin/env bash
# The gate's openspec step against a deliberately broken fixture spec (just/tests/ci-output-cases/openspec-broken): it fails with the
# fixture's error line under the step, an empty tree and a missing CLI fail too, and the repository's own specs pass.
set -euo pipefail
cd "$(dirname "$0")/../.."
work="$(pwd)/tmp/openspec-test"
rm -rf "$work"
mkdir -p "$work/broken/just/scripts" "$work/empty/just/scripts"
cp -r just/tests/ci-output-cases/openspec-broken/openspec "$work/broken/"
cp just/scripts/{openspec-check.sh,project-tools.sh} "$work/broken/just/scripts/"
cp just/scripts/{openspec-check.sh,project-tools.sh} "$work/empty/just/scripts/"

mkdir -p "$work/fake-bin"
cat >"$work/fake-bin/openspec" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$FAKE_REPORT"
EOF
chmod +x "$work/fake-bin/openspec"
for report in '{"summary":{"totals":{"items":0}}}' '{"summary":{"totals":{"items":0,"failed":0}}'; do
    status=0
    (cd "$work/empty" && MISE_DATA_DIR= PATH="$work/fake-bin:$PATH" FAKE_REPORT="$report" bash just/scripts/openspec-check.sh) >"$work/fake.log" 2>&1 || status=$?
    if [[ "$report" == *'}}}' ]]; then
        expected='error: openspec validated no spec and no change'
    else
        expected='error: openspec report is invalid or incomplete'
    fi
    [ "$status" -eq 1 ] && grep -Fxq "$expected" "$work/fake.log" && ! grep -Fq 'integer expression expected' "$work/fake.log" \
        || { echo 'FAIL fake openspec report'; cat "$work/fake.log"; exit 1; }
done

cat >"$work/fake-bin/openspec" <<'EOF'
#!/usr/bin/env bash
if [ "${EMPTY_REPORT:-0}" -eq 0 ]; then
    for n in $(seq 1 21); do printf 'cli stdout %s\n' "$n"; printf 'cli stderr %s\n' "$n" >&2; done
fi
[ "${FAKE_EXIT:-137}" != 124 ] || printf "timeout: sending signal TERM to command 'bash'\n" >&2
exit "${FAKE_EXIT:-137}"
EOF
status=0
(cd "$work/empty" && MISE_DATA_DIR= PATH="$work/fake-bin:$PATH" bash just/scripts/openspec-check.sh) >"$work/killed.log" 2>&1 || status=$?
[ "$status" -eq 1 ] && grep -Fxq 'error: openspec report is invalid or incomplete' "$work/killed.log" \
    && grep -Fxq 'openspec CLI exit status: 137' "$work/killed.log" && ! grep -Fq 'timed out' "$work/killed.log" \
    && grep -Fxq 'cli stdout 20' "$work/killed.log" && grep -Fxq 'cli stderr 20' "$work/killed.log" \
    && ! grep -Fq 'cli stdout 21' "$work/killed.log" && ! grep -Fq 'cli stderr 21' "$work/killed.log" \
    && grep -Fq "HOME=${HOME:-<unset>}" "$work/killed.log" && grep -Eq '^(MemAvailable:|free memory: unavailable)' "$work/killed.log" \
    && grep -Eq '^openspec elapsed: [0-9]+s$' "$work/killed.log" && grep -Eq '^HOME writable: (yes|no)$' "$work/killed.log" \
    && grep -Fxq 'ulimit (first 20 lines):' "$work/killed.log" \
    && grep -rlq 'cli stderr 21' "$work/empty/tmp/openspec-test" \
    || { echo 'FAIL a_killed_cli_is_explained_in_the_failure_line'; cat "$work/killed.log"; exit 1; }
status=0
(cd "$work/empty" && MISE_DATA_DIR= PATH="$work/fake-bin:$PATH" EMPTY_REPORT=1 FAKE_EXIT=0 bash just/scripts/openspec-check.sh) >"$work/killed-empty.log" 2>&1 || status=$?
[ "$status" -eq 1 ] && [ "$(grep -c '^<empty>$' "$work/killed-empty.log")" -eq 2 ] \
    && grep -Fxq 'openspec CLI exit status: 0' "$work/killed-empty.log" \
    && grep -Eq '^openspec elapsed: [0-9]+s$' "$work/killed-empty.log" \
    || { echo 'FAIL a_silent_cli_is_explained_in_the_failure_line'; cat "$work/killed-empty.log"; exit 1; }

status=0
(cd "$work/empty" && MISE_DATA_DIR= PATH="$work/fake-bin:$PATH" FAKE_EXIT=124 bash just/scripts/openspec-check.sh) >"$work/exit-124.log" 2>&1 || status=$?
[ "$status" -eq 1 ] && grep -Fxq 'openspec CLI exit status: 124' "$work/exit-124.log" \
    && grep -Fxq 'error: openspec report is invalid or incomplete' "$work/exit-124.log" \
    && ! grep -Fq 'timed out' "$work/exit-124.log" \
    || { echo 'FAIL ordinary exit 124 misclassified'; cat "$work/exit-124.log"; exit 1; }

cat >"$work/fake-bin/timeout" <<'EOF'
#!/usr/bin/env bash
[ "$1 $2 $3 $4" = '-v -k 5s 120s' ] || exit 99
for n in $(seq 1 21); do printf 'timeout stdout %s\n' "$n"; printf 'timeout stderr %s\n' "$n" >>"${!#}"; done
printf "timeout: sending signal TERM to command 'bash'\n" >&2
exit 124
EOF
chmod +x "$work/fake-bin/timeout"
status=0
(cd "$work/empty" && MISE_DATA_DIR= PATH="$work/fake-bin:$PATH" bash just/scripts/openspec-check.sh) >"$work/timeout.log" 2>&1 || status=$?
[ "$status" -eq 1 ] && grep -Fxq 'error: openspec validate --all --strict --json timed out after 120s' "$work/timeout.log" \
    && grep -Fxq 'openspec CLI exit status: 124' "$work/timeout.log" \
    && grep -Fxq 'timeout stdout 21' "$work/timeout.log" && grep -Fxq 'timeout stderr 21' "$work/timeout.log" \
    && ! grep -Fxq 'timeout stdout 1' "$work/timeout.log" && ! grep -Fxq 'timeout stderr 1' "$work/timeout.log" \
    && grep -Fq "HOME=${HOME:-<unset>}" "$work/timeout.log" && grep -Eq '^(MemAvailable:|free memory: unavailable)' "$work/timeout.log" \
    || { echo 'FAIL openspec timeout diagnostics'; cat "$work/timeout.log"; exit 1; }
rm "$work/fake-bin/timeout"

mkdir -p "$work/slow-bin"
cat >"$work/slow-bin/timeout" <<'EOF'
#!/usr/bin/env bash
shift 4
exec "$REAL_TIMEOUT" -v -k 0.1s 0.1s "$@"
EOF
cat >"$work/slow-bin/openspec" <<'EOF'
#!/usr/bin/env bash
printf 'slow CLI started\n' >&2
exec sleep 5
EOF
chmod +x "$work/slow-bin/"*
status=0
(cd "$work/empty" && REAL_TIMEOUT="$(command -v timeout)" PATH="$work/slow-bin:$PATH" bash just/scripts/openspec-check.sh) >"$work/slow.log" 2>&1 || status=$?
[ "$status" -eq 1 ] && grep -Fq 'timed out after 120s' "$work/slow.log" && grep -Fxq 'slow CLI started' "$work/slow.log" \
    || { echo 'FAIL openspec timeout stops a slow CLI'; cat "$work/slow.log"; exit 1; }
cat >"$work/slow-bin/openspec" <<'EOF'
#!/usr/bin/env bash
trap '' TERM
printf '%s\n' '{"summary":{"totals":{"items":1,"failed":0}},"items":[]}'
printf 'term ignored\n' >&2
while :; do :; done
EOF
status=0
(cd "$work/empty" && REAL_TIMEOUT="$(command -v timeout)" PATH="$work/slow-bin:$PATH" bash just/scripts/openspec-check.sh) >"$work/ignore-term.log" 2>&1 || status=$?
[ "$status" -eq 1 ] && grep -Fq 'timed out after 120s' "$work/ignore-term.log" \
    && grep -Fxq 'openspec CLI exit status: 137' "$work/ignore-term.log" && grep -Fxq 'term ignored' "$work/ignore-term.log" \
    && grep -Fq '"items":1' "$work/ignore-term.log" \
    || { echo 'FAIL openspec timeout after ignored TERM'; cat "$work/ignore-term.log"; exit 1; }

. just/scripts/ci-step.sh
fixture_step_reported() {
    grep -Eq '^gate openspec: FAILED \(exit 1\) in ([0-9]+m)?[0-9]+s$' "$1"
}
for seconds in 2 78 3600; do
    printf '[step 1 openspec: started]\n[step 1 openspec: failed (exit 1) in %ss]\n' "$seconds" >"$work/timing.log"
    just/scripts/ci-report.sh gate "$work/timing.log" 1 0 >"$work/timing.report" || true
    fixture_step_reported "$work/timing.report" || { echo "FAIL fixture step duration ${seconds}s"; cat "$work/timing.report"; exit 1; }
done
check_broken_fixture() {
    status=0
    (cd "$work/broken" && WRQ_CI_DEPTH=1 step openspec bash just/scripts/openspec-check.sh) >"$work/broken.log" 2>&1 || status=$?
    [ "$status" -eq 1 ] || { echo "FAIL openspec step on the broken fixture ended with exit $status, not 1"; cat "$work/broken.log"; exit 1; }
    cp "$work/broken.log" "$work/ci-gate.log"
    just/scripts/ci-report.sh gate "$work/ci-gate.log" 1 0 >"$work/broken.report" || true
    fixture_step_reported "$work/broken.report" \
        || { echo 'FAIL the report does not show the failed openspec step'; cat "$work/broken.report" "$work/broken.log"; exit 1; }
    grep -Fxq 'spec/broken requirements.0.text: Requirement must contain SHALL or MUST keyword' "$work/broken.report" \
        || { echo 'FAIL the report does not show the fixture spec error line'; cat "$work/broken.report" "$work/broken.log"; exit 1; }
}
check_broken_fixture

status=0
(MISE_DATA_DIR= PATH="$work/fake-bin:$PATH" check_broken_fixture) >"$work/invalid-fixture.log" 2>&1 || status=$?
[ "$status" -eq 1 ] && grep -Fxq 'FAIL the report does not show the fixture spec error line' "$work/invalid-fixture.log" \
    && grep -Fxq 'openspec CLI exit status: 137' "$work/invalid-fixture.log" \
    && grep -Fxq 'cli stderr 20' "$work/invalid-fixture.log" \
    || { echo 'FAIL invalid fixture diagnostics'; cat "$work/invalid-fixture.log"; exit 1; }

status=0
(cd "$work/empty" && bash just/scripts/openspec-check.sh) >"$work/empty.log" 2>&1 || status=$?
[ "$status" -eq 1 ] && grep -Fxq 'error: openspec validated no spec and no change' "$work/empty.log" \
    || { echo 'FAIL an empty tree must fail the openspec step'; cat "$work/empty.log"; exit 1; }

status=0
MISE_DATA_DIR= PATH=/nonexistent "$(command -v bash)" just/scripts/openspec-check.sh >"$work/missing.log" 2>&1 || status=$?
[ "$status" -eq 1 ] && grep -Fq 'error: openspec CLI not found' "$work/missing.log" \
    || { echo 'FAIL a missing CLI must fail the openspec step'; cat "$work/missing.log"; exit 1; }

bash just/scripts/openspec-check.sh >"$work/repo.log"
echo "openspec-test: broken fixture, empty tree and missing CLI fail; the repository passes ($(cat "$work/repo.log"))"
