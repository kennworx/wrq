#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/npm-layout-XXXXXX")
trap 'rm -rf "$work"' EXIT
# Exercise the installer's actual checks without running mise or accessing the network.
for function in npm_file playwright_directory verify_playwright_chromium quint_directory verify_quint_evaluator verify_download; do
    awk -v start="$function() {" '$0 == start { printing=1 } printing { print; if ($0 == "}") exit }' docker/job-image/wrq-tools-install >> "$work/functions"
done
source "$work/functions"
declare -A downloads=([npm-http]='npm:@typespec/http')
export MISE_DATA_DIR="$work/data" PLAYWRIGHT_BROWSERS_PATH="$work/browsers" QUINT_HOME="$work/quint"
for layout in lib/node_modules node_modules; do
    p="$MISE_DATA_DIR/installs/npm-playwright-core/1.56.1"
    q="$MISE_DATA_DIR/installs/npm-informalsystems-quint/0.34.0"
    n="$work/npm"
    mkdir -p "$p/$layout/playwright-core" "$q/$layout/@informalsystems/quint/dist/src/rust" "$n/$layout/@typespec/http" "$PLAYWRIGHT_BROWSERS_PATH/chromium-1194/chrome-linux" "$QUINT_HOME/rust-evaluator-v0.8.0"
    printf '{"browsers":[{"name":"chromium","revision":"1194"}]}' > "$p/$layout/playwright-core/browsers.json"
    printf "exports.QUINT_EVALUATOR_VERSION = 'v0.8.0';\n" > "$q/$layout/@informalsystems/quint/dist/src/rust/binaryManager.js"
    printf '{"name":"@typespec/http","version":"1.18.0"}' > "$n/$layout/@typespec/http/package.json"
    printf binary > "$PLAYWRIGHT_BROWSERS_PATH/chromium-1194/chrome-linux/chrome"
    printf binary > "$QUINT_HOME/rust-evaluator-v0.8.0/quint_evaluator"
    chmod +x "$PLAYWRIGHT_BROWSERS_PATH/chromium-1194/chrome-linux/chrome" "$QUINT_HOME/rust-evaluator-v0.8.0/quint_evaluator"
    touch "$PLAYWRIGHT_BROWSERS_PATH/chromium-1194/INSTALLATION_COMPLETE"
    browser="$PLAYWRIGHT_BROWSERS_PATH/chromium-1194"
    old="$browser/chrome-linux/chrome"
    new="$browser/chrome-linux64/chrome"
    [[ $(verify_playwright_chromium 1.56.1 "$p") == *"$old"* ]]
    mkdir -p "$browser/chrome-linux64"
    cp "$old" "$new"
    [[ $(verify_playwright_chromium 1.56.1 "$p") == *"$new"* ]]
    rm "$old"
    [[ $(verify_playwright_chromium 1.56.1 "$p") == *"$new"* ]]
    chmod -x "$new"
    if verify_playwright_chromium 1.56.1 "$p" >"$work/out" 2>"$work/error"; then exit 1; fi
    grep -F "$old" "$work/error" >/dev/null
    grep -F "$new" "$work/error" >/dev/null
    rm "$new"
    if verify_playwright_chromium 1.56.1 "$p" >"$work/out" 2>"$work/error"; then exit 1; fi
    grep -F "$old" "$work/error" >/dev/null
    grep -F "$new" "$work/error" >/dev/null
    verify_quint_evaluator "$q" "$QUINT_HOME"
    verify_download npm-http 1.18.0 "$n"
    rm -rf "$p/$layout" "$q/$layout" "$n/$layout"
    if verify_playwright_chromium 1.56.1 "$p" 2>/dev/null || verify_quint_evaluator "$q" "$QUINT_HOME" 2>/dev/null || verify_download npm-http 1.18.0 "$n" 2>/dev/null; then
        echo 'missing package accepted' >&2; exit 1
    fi
done
echo 'npm package layouts and missing packages checked'
