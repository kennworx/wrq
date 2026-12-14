#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/aube-test-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp "${INSTALLER:-docker/job-image/wrq-tools-install}" "$work/installer"
cp just/tests/mise-aube-fake.sh "$work/bin/mise"; chmod +x "$work/bin/mise"
printf '[[tools."npm:@typespec/http"]]\nversion = "1.18.0"\n' > "$work/project/mise.lock"
printf 'aaaaaaaaaaaaaaaa\n' > "$work/project/graph"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960
cd "$work/project"
run() { bash "$work/installer"; }
run
record="$TEST_ROOT/.wrq-complete/npm-http-1.18.0~aube~aaaaaaaaaaaaaaaa"
test -f "$record"
run
[[ $(wc -l < calls) = 1 ]]
# An invalid second graph is never repaired or published.
printf 'bbbbbbbbbbbbbbbb\n' > graph
p="$TEST_ROOT/mise/data/installs/npm-typespec-http/1.18.0~aube~bbbbbbbbbbbbbbbb"
mkdir -p "$p/node_modules/@typespec/http"; touch "$p/installed"
printf '{"name":"wrong","version":"1.18.0"}' > "$p/node_modules/@typespec/http/package.json"
if run; then echo 'invalid graph accepted' >&2; exit 1; fi
test ! -e "$TEST_ROOT/.wrq-complete/npm-http-1.18.0~aube~bbbbbbbbbbbbbbbb"
grep -F '"name":"wrong"' "$p/node_modules/@typespec/http/package.json"
[[ $(wc -l < calls) = 1 ]]
# An incomplete marker must not remove a half-installed graph.
printf 'cccccccccccccccc\n' > graph
p="$TEST_ROOT/mise/data/installs/npm-typespec-http/1.18.0~aube~cccccccccccccccc"
mkdir -p "$p" "$TEST_ROOT/mise/cache/npm-typespec-http/1.18.0~aube~cccccccccccccccc"
touch "$p/partial" "$TEST_ROOT/mise/cache/npm-typespec-http/1.18.0~aube~cccccccccccccccc/incomplete"
if run; then echo 'incomplete graph accepted' >&2; exit 1; fi
test -e "$p/partial"
test -e "$TEST_ROOT/mise/cache/npm-typespec-http/1.18.0~aube~cccccccccccccccc/incomplete"
test ! -e "$TEST_ROOT/.wrq-complete/npm-http-1.18.0~aube~cccccccccccccccc"
[[ $(wc -l < calls) = 1 ]]
echo 'aube invalid and incomplete graphs preserved'
