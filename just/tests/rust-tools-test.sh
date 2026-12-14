#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-tools-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-install "$work/installer"
cp just/tests/rust-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
printf '[[tools.rust]]\nversion = "1.99.1"\n[tools.rust.options]\ncomponents = "clippy,rustfmt,llvm-tools-preview"\n' > "$work/project/mise.lock"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960 WRQ_TOOLS_RETRY_DELAY_SCALE=0
# Exercise mise's short toolchain name for every probe, regardless of the caller.
export RUSTUP_TOOLCHAIN=1.99.1
cd "$work/project"
touch timeout-once
bash "$work/installer" >"$work/cold.log" 2>&1 || {
    status=$?
    printf 'rust-tools-test: cold installer failed (exit %s)\n' "$status" >&2
    cat "$work/cold.log" >&2
    exit "$status"
}
grep -F 'cold install failed (attempt 1/3' "$work/cold.log" >/dev/null
for part in rustc cargo clippy rustfmt llvm-cov llvm-profdata; do test -f "$TEST_ROOT/.wrq-complete/rust-$part-1.99.1"; done
entry="$TEST_ROOT/mise/data/installs/rust/1.99.1"
test -x "$entry/bin/cargo"
mkdir -p "$TEST_ROOT/mise/data/installs/rust/.staged-99999999-orphan"
bash "$work/installer" >"$work/warm.log" 2>&1
test -d "$TEST_ROOT/mise/data/installs/rust/.staged-99999999-orphan"
test -x "$entry/bin/cargo"
[[ $(wc -l < installs) == 2 ]]
rm "$TEST_ROOT/.wrq-complete/rust-rustfmt-1.99.1"
bash "$work/installer" >"$work/record.log" 2>&1
test -f "$TEST_ROOT/.wrq-complete/rust-rustfmt-1.99.1"
[[ $(wc -l < installs) == 2 ]]
base="$TEST_ROOT/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu"
for path in "$TEST_ROOT/cargo/bin/cargo" "$base/bin/rustc" "$base/bin/rustfmt"; do
    mv "$path" "$path.saved"
    if bash "$work/installer" >"$work/fail.log" 2>&1; then echo "failed verification accepted: $path" >&2; exit 1; fi
    grep -F 'refusing to repair' "$work/fail.log" >/dev/null
    [[ $(wc -l < installs) == 2 && ! -e uninstalls ]]
    if [[ $path == "$base/bin/"* ]]; then test ! -f "$TEST_ROOT/.wrq-complete/rust-${path##*/}-1.99.1"; fi
    mv "$path.saved" "$path"
    bash "$work/installer" >"$work/reverified.log" 2>&1
done
printf 'Rust cold, warm and fail-closed checks passed\n'
