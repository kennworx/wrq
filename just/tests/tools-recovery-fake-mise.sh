#!/bin/sh
set -eu
root=/opt/wrq/tools
package="$root/mise/data/installs/npm-playwright-core/1.56.1"
browser="$root/playwright/chromium-1194"
make_package() {
  mkdir -p "$package/lib/node_modules/playwright-core"
  printf '{"browsers":[{"name":"chromium","revision":"1194"}]}' > "$package/lib/node_modules/playwright-core/browsers.json"
}
case "${1:-} ${2:-}" in
  'env --json') printf '{}\n' ;;
  'ls --json') cat /project/tools.json ;;
  'install --locked')
    case "${3:-}" in
      --dry-run-code) [ ! -f /project/forcecold ] && [ -d "$package" ] ;;
      '')
        printf 'all\n' >> /project/installs
        if [ -f /project/grow ]; then truncate -s 2000000 "$root/growth"; rm /project/grow; fi
        if [ ! -d "$package" ]; then
          make_package
          mkdir -p "$browser/chrome-linux"
          printf partial > "$browser/chrome-linux/chrome"
          if [ -f /project/kill ]; then rm /project/kill; kill -9 "$$"; fi
          chmod +x "$browser/chrome-linux/chrome"
          touch "$browser/INSTALLATION_COMPLETE"
        fi ;;
      npm:@informalsystems/quint@0.34.0)
        quint="$root/mise/data/installs/npm-informalsystems-quint/0.34.0"
        evaluator="$root/quint/rust-evaluator-v0.8.0"
        printf 'quint-retry\n' >> /project/installs
        test ! -e "$root/.wrq-complete/quint-evaluator-0.34.0"
        test ! -e "$quint" && test ! -e "$evaluator"
        mkdir -p "$quint/lib/node_modules/@informalsystems/quint/dist/src/rust" "$evaluator"
        printf "exports.QUINT_EVALUATOR_VERSION = 'v0.8.0';\n" > "$quint/lib/node_modules/@informalsystems/quint/dist/src/rust/binaryManager.js"
        printf complete > "$evaluator/quint_evaluator"
        chmod +x "$evaluator/quint_evaluator" ;;
      npm:playwright-core@1.56.1)
        printf 'retry\n' >> /project/installs
        test ! -e "$root/.wrq-complete/playwright-chromium-1.56.1"
        test ! -e "$package"
        test ! -e "$browser"
        make_package
        mkdir -p "$browser/chrome-linux"
        if [ ! -f /project/fail ]; then
          printf complete > "$browser/chrome-linux/chrome"
          chmod +x "$browser/chrome-linux/chrome"
          touch "$browser/INSTALLATION_COMPLETE"
        fi ;;
      *) echo "unexpected target: $3" >&2; exit 1 ;;
    esac ;;
  *) echo "unexpected mise call: $*" >&2; exit 1 ;;
esac
