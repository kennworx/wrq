#!/bin/sh
set -eu
case "${1:-} ${2:-}" in
  'env --json') printf '{}\n' ;;
  'ls --json') cat /project/tools.json ;;
  'install --locked')
    case "${3:-}" in
      --dry-run-code) exit 0 ;;
      '') printf 'install\n' >> /project/installs ;;
      npm:playwright-core@1.56.1)
        package=/opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1/lib/node_modules/playwright-core
        mkdir -p "$package" /opt/wrq/tools/playwright/chromium-1194/chrome-linux
        printf '{"browsers":[{"name":"chromium","revision":"1194"}]}' > "$package/browsers.json"
        if [ "$(cat /project/broken)" = executable ]; then touch /opt/wrq/tools/playwright/chromium-1194/INSTALLATION_COMPLETE; fi ;;
      npm:@informalsystems/quint@0.34.0)
        package=/opt/wrq/tools/mise/data/installs/npm-informalsystems-quint/0.34.0/lib/node_modules/@informalsystems/quint/dist/src/rust
        mkdir -p "$package"
        printf "exports.QUINT_EVALUATOR_VERSION = 'v0.8.0';\n" > "$package/binaryManager.js"
        if [ "$(cat /project/broken)" = executable ]; then mkdir -p /opt/wrq/tools/quint/rust-evaluator-v0.8.0; fi ;;
      *) exit 1 ;;
    esac ;;
  *) echo "unexpected mise call: $*" >&2; exit 1 ;;
esac
