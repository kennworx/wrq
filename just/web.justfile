# Run the UI tests and production build with the locked tools, inside CI or the web image.
web-test:
    #!/usr/bin/env bash
    set -euo pipefail
    expected="v$(<just/deps/node.version)"
    actual=$(node --version)
    if [[ "$actual" != "$expected" ]]; then
        echo "error: web requires Node $expected; found $actual" >&2
        exit 1
    fi
    echo "Web Node $actual"
    cd ui
    pnpm=(npx --yes "$(node -p 'require("./package.json").packageManager')")
    store_args=()
    if [[ -d /var/cache/pnpm-store && -w /var/cache/pnpm-store ]]; then
        store_args=(--store-dir /var/cache/pnpm-store --prefer-offline)
    fi
    "${pnpm[@]}" install --frozen-lockfile --network-concurrency 4 --fetch-retries 5 "${store_args[@]}"
    "${pnpm[@]}" test
    "${pnpm[@]}" build
