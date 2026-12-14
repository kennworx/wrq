#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/cargo-tools-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-install "$work/installer"
cp just/tests/cargo-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
printf '[[tools."cargo:example/tool"]]\nversion = "1"\n[[tools.sccache]]\nversion = "2"\n' > "$work/project/mise.lock"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960 WRQ_TOOLS_RETRY_DELAY_SCALE=0
cd "$work/project"
bash "$work/installer"
printf 'sccache@2\ncargo:example/tool@1\n' > expected
diff -u expected calls
: > calls
bash "$work/installer"
test ! -s calls
rm -rf "$TEST_ROOT/mise/data/installs/cargo-example-tool"
bash "$work/installer"
printf 'cargo:example/tool@1\n' > expected
diff -u expected calls
echo 'cargo dependency cold, warm and selective installs passed'
