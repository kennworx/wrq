#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-selective-XXXXXX")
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
printf '[[tools.node]]\nversion = "22.14.0"\n' >> mise.lock
touch with-node
before=$(sha256sum "$TEST_ROOT/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu/bin/rustfmt")
: > installs
bash "$work/installer" > "$work/mixed.log" 2>&1
[[ $(<installs) == node@22.14.0 ]] || { echo 'installer did not install only node@22.14.0' >&2; exit 1; }
echo 'only_the_missing_tool_is_installed passed'
[[ $(sha256sum "$TEST_ROOT/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu/bin/rustfmt") == "$before" ]] || { echo 'verified Rust was modified' >&2; exit 1; }
[[ ! -f rust-modified ]] || { echo 'fake mise modified verified Rust' >&2; exit 1; }
echo 'a_cold_tool_installs_without_touching_a_verified_tool passed'

version=rev:0123456789012345678901234567890123456789
printf '[[tools."cargo:https://github.com/example/tool"]]\nversion = "%s"\n' "$version" >> mise.lock
touch cold-once
: > installs
bash "$work/installer" > "$work/rev-cold.log" 2>&1
[[ $(<installs) == "cargo:https://github.com/example/tool@$version" ]]
: > installs
touch cold-once
bash "$work/installer" > "$work/rev-present.log" 2>&1
[[ ! -s installs ]]
echo 'revision_installed_once passed'
for hostile in '../x' 'a b' 'a;z'; do
    printf '[[tools.bad]]\nversion = "%s"\n' "$hostile" > mise.lock
    touch cold-once
    if bash "$work/installer" > "$work/hostile.log" 2>&1; then status=0; else status=$?; fi
    [[ $status == 70 ]] && grep -q 'invalid locked tool or version' "$work/hostile.log"
done
echo 'hostile_versions_refused passed'
