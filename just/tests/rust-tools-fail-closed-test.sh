#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-fail-closed-XXXXXX")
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
bash "$work/installer" > "$work/cold.log" 2>&1
base="$TEST_ROOT/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu"
entry="$TEST_ROOT/mise/data/installs/rust/1.99.1"
rm -rf "$entry"
ln -s "$TEST_ROOT/cargo/bin" "$entry"
rm "$TEST_ROOT/.wrq-complete/rust-rustfmt-1.99.1"
touch stale-removes-entry
count=$(wc -l < installs)
bash "$work/installer" > "$work/stale.log" 2>&1
[[ $(readlink "$entry") == "$TEST_ROOT/cargo/bin" && $(wc -l < installs) == "$count" && ! -e uninstalls ]]
test -f "$TEST_ROOT/.wrq-complete/rust-rustfmt-1.99.1"
echo 'missing_record_preserves_verified_legacy_entry passed'
rm "$entry"
bash "$work/installer" > "$work/missing-entry.log" 2>&1
[[ -x $entry/cargo && $(wc -l < installs) == "$count" && ! -e uninstalls ]]
echo 'missing_entry_is_restored_without_reinstall passed'
rm "$base/bin/rustfmt"
find "$TEST_ROOT/.wrq-complete" -type f -printf '%f %T@\n' | sort > "$work/before"
count=$(wc -l < installs)
if bash "$work/installer" > "$work/failure.log" 2>&1; then echo 'failed verification accepted' >&2; exit 1; fi
find "$TEST_ROOT/.wrq-complete" -type f -printf '%f %T@\n' | sort > "$work/after"
grep -v '^rust-rustfmt-' "$work/before" > "$work/expected"
cmp "$work/expected" "$work/after"
[[ $(wc -l < installs) == "$count" && ! -e uninstalls && ! -e $base/bin/rustfmt ]] || { echo 'failed toolchain was repaired' >&2; exit 1; }
grep -F 'refusing' "$work/failure.log" >/dev/null
echo 'a_tool_that_fails_verification_is_not_repaired_in_place passed'
mkdir -p "$TEST_ROOT/mise/cache/rust/1.99.1"
touch "$TEST_ROOT/mise/cache/rust/1.99.1/incomplete"
if bash "$work/installer" > "$work/marker.log" 2>&1; then echo 'incomplete tool accepted' >&2; exit 1; fi
test -e "$TEST_ROOT/mise/data/installs/rust/1.99.1"
test -f "$TEST_ROOT/mise/cache/rust/1.99.1/incomplete"
find "$TEST_ROOT/.wrq-complete" -type f -printf '%f %T@\n' | sort > "$work/after-marker"
cmp "$work/expected" "$work/after-marker"
[[ $(wc -l < installs) == "$count" && ! -e uninstalls ]]
grep -F 'refusing to remove' "$work/marker.log" >/dev/null
echo 'an_incomplete_marker_does_not_remove_an_existing_tool passed'
