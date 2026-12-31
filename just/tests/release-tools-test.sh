#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/release-tools-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-install "$work/installer"
cp just/tests/release-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
for tool in github:nextest-rs/nextest github:taiki-e/cargo-llvm-cov github:minikin/cargo-crap github:mozilla/sccache github:casey/just; do printf '[[tools."%s"]]\nversion = "1"\n' "$tool"; done > "$work/project/mise.lock"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960
cd "$work/project"
bash "$work/installer" >"$work/cold.log" 2>&1
for tool in nextest llvm-cov crap sccache just; do test -f "$TEST_ROOT/.wrq-complete/release-$tool-1"; done
[ "$(wc -l < "$work/project/installs")" = 5 ]
bash "$work/installer" >"$work/warm.log" 2>&1
[ "$(wc -l < "$work/project/installs")" = 5 ]
mv "$TEST_ROOT/mise/data/installs/github-casey-just/1/bin/just" "$work/saved"
if bash "$work/installer" >"$work/fail.log" 2>&1; then
    echo 'failed verification accepted' >&2; exit 1
fi
test -f "$TEST_ROOT/.wrq-complete/release-just-1"
[ "$(wc -l < "$work/project/installs")" = 5 ]
mv "$work/saved" "$TEST_ROOT/mise/data/installs/github-casey-just/1/bin/just"
touch "$TEST_PROJECT/broken-llvm"
if bash "$work/installer" >"$work/diagnostic.log" 2>&1; then
    echo 'broken release tool accepted' >&2; exit 1
fi
grep -F 'cargo-llvm-cov llvm-cov --version' "$work/diagnostic.log" >/dev/null
grep -F 'exit 42' "$work/diagnostic.log" >/dev/null
grep -Fx 'llvm diagnostic 20' "$work/diagnostic.log" >/dev/null
if grep -Fx 'llvm diagnostic 21' "$work/diagnostic.log"; then
    echo 'release diagnostic exceeded 20 lines' >&2; exit 1
fi
rm "$TEST_PROJECT/broken-llvm"
touch "$TEST_PROJECT/empty-llvm"
if bash "$work/installer" >"$work/empty.log" 2>&1; then
    echo 'empty release version accepted' >&2; exit 1
fi
# r[verify jobs.tools-verification]
grep -F 'release-llvm-cov: unexpected version output' "$work/empty.log" >/dev/null
grep -Fx 'empty diagnostic 20' "$work/empty.log" >/dev/null
if grep -Fx 'empty diagnostic 21' "$work/empty.log"; then
    echo 'empty-output diagnostic exceeded 20 lines' >&2; exit 1
fi
printf 'release tool cold, warm and fail-closed checks passed\n'
