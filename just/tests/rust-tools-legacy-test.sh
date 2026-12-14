#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-legacy-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-install "$work/installer"
cp just/tests/rust-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
printf '[[tools.rust]]\nversion = "1.99.1"\n[tools.rust.options]\ncomponents = "clippy,rustfmt,llvm-tools-preview"\n' > "$work/project/mise.lock"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960 WRQ_TOOLS_RETRY_DELAY_SCALE=0
cd "$work/project"
bash "$work/installer" > "$work/cold.log" 2>&1
entry="$TEST_ROOT/mise/data/installs/rust/1.99.1"
rm -rf "$entry"
ln -s "$TEST_ROOT/cargo/bin" "$entry"
before=$(wc -l < installs)
find "$TEST_ROOT/.wrq-complete" -type f -printf '%f %T@\n' | sort > "$work/before"
bash "$work/installer" > "$work/warm.log" 2>&1
[[ $(wc -l < installs) == "$before" ]] || { echo 'legacy symlink caused an install' >&2; exit 1; }
[[ ! -e uninstalls ]] || { echo 'legacy symlink caused an uninstall' >&2; exit 1; }
[[ $(readlink "$entry") == "$TEST_ROOT/cargo/bin" ]] || { echo 'legacy symlink was replaced' >&2; exit 1; }
find "$TEST_ROOT/.wrq-complete" -type f -printf '%f %T@\n' | sort > "$work/after"
cmp "$work/before" "$work/after"
echo 'a_verified_legacy_symlink_is_warm_without_writes passed'
printf '[[tools.node]]\nversion = "22.14.0"\n' >> mise.lock
touch with-node
: > installs
bash "$work/installer" > "$work/cold-other.log" 2>&1
[[ $(<installs) == node@22.14.0 ]] || { echo 'cold tool caused an unexpected install' >&2; exit 1; }
[[ ! -e rust-modified ]] || { echo 'cold tool modified Rust' >&2; exit 1; }
[[ ! -e uninstalls ]] || { echo 'verified legacy toolchain was uninstalled' >&2; exit 1; }
[[ $(readlink "$entry") == "$TEST_ROOT/cargo/bin" ]] || { echo 'verified legacy symlink was replaced' >&2; exit 1; }
for part in rustc cargo clippy rustfmt llvm-cov llvm-profdata; do test -f "$TEST_ROOT/.wrq-complete/rust-$part-1.99.1"; done
echo 'a_verified_legacy_symlink_survives_a_cold_path passed'
touch broken-exec force-cold
if bash "$work/installer" > "$work/effective-failure.log" 2>&1; then echo 'failed effective probe accepted' >&2; exit 1; fi
[[ ! -e uninstalls ]] || { echo 'complete Rust was uninstalled after effective probe failed' >&2; exit 1; }
[[ $(readlink "$entry") == "$TEST_ROOT/cargo/bin" ]] || { echo 'legacy symlink replaced after effective probe failed' >&2; exit 1; }
for part in rustc cargo clippy rustfmt llvm-cov llvm-profdata; do test -f "$TEST_ROOT/.wrq-complete/rust-$part-1.99.1"; done
echo 'effective_probe_failure_preserves_complete_rust passed'
