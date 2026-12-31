#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/npm-tools-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-install "$work/installer"
cp just/tests/npm-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
printf '[[tools.node]]\nversion = "22.23.5"\n[[tools."npm:@fission-ai/openspec"]]\nversion = "1.3.1"\n[[tools."npm:@typespec/compiler"]]\nversion = "1.18.0"\n[[tools."npm:@typespec/http"]]\nversion = "1.18.0"\n[[tools."npm:@martynovs/typespec-rust-api"]]\nversion = "0.2.0"\n' > "$work/project/mise.lock"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960
cd "$work/project"
bash "$work/installer" >"$work/cold.log" 2>&1
for item in node-runtime-22.23.5 npm-openspec-1.3.1 npm-compiler-1.18.0 npm-http-1.18.0 npm-emitter-0.2.0; do test -f "$TEST_ROOT/.wrq-complete/$item"; done
bash "$work/installer" >"$work/warm.log" 2>&1
test "$(wc -l < "$work/project/installs")" = 5
base="$TEST_ROOT/mise/data/installs"
for entry in 'npm-fission-ai-openspec/1.3.1/bin/openspec' 'npm-typespec-compiler/1.18.0/bin/tsp'; do
    cp "$base/$entry" "$work/saved"
    printf '#!/bin/sh\nexit 1\n' > "$base/$entry"
    chmod +x "$base/$entry"
    before=$(wc -l < "$work/project/installs")
    if bash "$work/installer" >"$work/broken.log" 2>&1; then echo "broken entry accepted: $entry" >&2; exit 1; fi
    [[ $(wc -l < "$work/project/installs") == "$before" ]]
    cp "$work/saved" "$base/$entry"
done
for item in 'node-runtime:22.23.5:node/22.23.5/bin/node:node@22.23.5' 'node-runtime:22.23.5:node/22.23.5/bin/npm:node@22.23.5' 'node-runtime:22.23.5:node/22.23.5/bin/npx:node@22.23.5' 'npm-openspec:1.3.1:npm-fission-ai-openspec/1.3.1/bin/openspec:npm:@fission-ai/openspec@1.3.1' 'npm-compiler:1.18.0:npm-typespec-compiler/1.18.0/bin/tsp:npm:@typespec/compiler@1.18.0' 'npm-http:1.18.0:npm-typespec-http/1.18.0/lib/node_modules/@typespec/http/package.json:npm:@typespec/http@1.18.0' 'npm-emitter:0.2.0:npm-martynovs-typespec-rust-api/0.2.0/lib/node_modules/@martynovs/typespec-rust-api/package.json:npm:@martynovs/typespec-rust-api@0.2.0'; do
    id=${item%%:*}; rest=${item#*:}; version=${rest%%:*}; rest=${rest#*:}; path=${rest%%:*}; target=${rest#*:}
    mv "$base/$path" "$work/saved"
    before=$(wc -l < "$work/project/installs")
    if bash "$work/installer" >"$work/retry.log" 2>&1; then echo "missing entry accepted: $path" >&2; exit 1; fi
    [[ $(wc -l < "$work/project/installs") == "$before" ]]
    # r[verify jobs.tools-verification]
    test -f "$TEST_ROOT/.wrq-complete/$id-$version"
    mv "$work/saved" "$base/$path"
done
printf '{"name":"@martynovs/typespec-rust-api","version":"9.9.9"}\n' > "$base/npm-martynovs-typespec-rust-api/0.2.0/lib/node_modules/@martynovs/typespec-rust-api/package.json"
if bash "$work/installer" >"$work/version.log" 2>&1; then echo 'wrong version accepted' >&2; exit 1; fi
test -f "$TEST_ROOT/.wrq-complete/npm-emitter-0.2.0"
printf 'Node and npm fake cold, warm and fail-closed checks passed\n'
