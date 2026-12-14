#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-listing-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-install "$work/installer"
cp just/tests/rust-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960 WRQ_TOOLS_RETRY_DELAY_SCALE=0
cd "$work/project"
printf '[[tools.rust]]\nversion = "1.99.1"\n[tools.rust.options]\ncomponents = "clippy,rustfmt,llvm-tools-preview"\n' > mise.lock

a_failed_mise_listing_is_retried_and_then_succeeds() {
    printf '2\n' > list-failures
    bash "$work/installer" >"$work/retry.log" 2>&1 || return 1
    [[ $(<failures-at-install) == 0 ]] || return 1
    ! grep -Fq 'parse error' "$work/retry.log" || return 1
    test -f "$TEST_ROOT/.wrq-complete/rust-cargo-1.99.1"
}
a_listing_that_always_fails_exits_70_naming_the_command_and_error() {
    rm -rf "$TEST_ROOT"; rm -f installed list-failures
    touch list-always-fails
    local status=0
    bash "$work/installer" >"$work/failure.log" 2>&1 || status=$?
    [[ $status == 70 ]] && [[ $(wc -l < list-attempts) == 3 ]] && grep -Fq 'mise ls --json' "$work/failure.log" && grep -Fq 'rust' "$work/failure.log" && grep -Fq 'listing failed: simulated DNS error' "$work/failure.log"
}
a_cold_listing_with_inactive_tools_installs() {
    rm -rf "$TEST_ROOT"; rm -f installed list-always-fails
    touch inactive-until-installed
    bash "$work/installer" >"$work/inactive.log" 2>&1 || return 1
    test -f "$TEST_ROOT/.wrq-complete/rust-cargo-1.99.1" || return 1
    rm inactive-until-installed
}
a_download_that_fails_twice_then_succeeds_installs() {
    rm -rf "$TEST_ROOT"; rm -f installed installs list-always-fails
    printf '2\n' > download-failures
    bash "$work/installer" >"$work/download-retry.log" 2>&1 || return 1
    [[ $(wc -l < installs) == 3 ]] && test -f "$TEST_ROOT/.wrq-complete/rust-cargo-1.99.1"
}
a_download_that_always_fails_exits_70_naming_tool_and_url() {
    rm -rf "$TEST_ROOT"; rm -f installed installs download-failures
    touch download-always-fails
    printf '\n[[tools."example"]]\nversion = "2.0"\n[tools."example"."platforms.linux-x64"]\nurl = "https://example.invalid/tool.tar.gz"\n\n[[tools."npm:example"]]\nversion = "3.0"\n' >> mise.lock
    local status=0
    bash "$work/installer" >"$work/download-failure.log" 2>&1 || status=$?
    [[ $status == 70 ]] && [[ $(wc -l < installs) == 3 ]] && grep -Fq 'rust 1.99.1 unknown' "$work/download-failure.log" && grep -Fq 'example 2.0 https://example.invalid/tool.tar.gz' "$work/download-failure.log" && grep -Fq 'npm:example 3.0 unknown' "$work/download-failure.log" && grep -Fq 'not installed: rust 1.99.1' "$work/download-failure.log" && grep -Fq 'DNS failure' "$work/download-failure.log"
}
failed=0
for test in a_failed_mise_listing_is_retried_and_then_succeeds a_listing_that_always_fails_exits_70_naming_the_command_and_error a_cold_listing_with_inactive_tools_installs a_download_that_fails_twice_then_succeeds_installs a_download_that_always_fails_exits_70_naming_tool_and_url; do
    if "$test"; then printf 'PASS %s\n' "$test"; else printf 'FAIL %s\n' "$test" >&2; failed=1; fi
done
exit "$failed"
