#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
source "$root/just/scripts/project-tools.sh"
cd "$root/contracts"
# TypeSpec resolves packages from the contracts directory, not npm's global prefix.
linked=0
cleanup() {
    if [ "$linked" = 1 ]; then rm -rf node_modules; fi
}
trap cleanup EXIT
if [ ! -e node_modules ]; then
    if [ -n "${MISE_DATA_DIR:-}" ]; then
        mkdir node_modules
        linked=1
        project_typespec_modules node_modules
    else
        ln -s "$(npm root -g)" node_modules
        linked=1
    fi
fi
compiler=$(node -p "require('./node_modules/@typespec/compiler/package.json').version")
emitter=$(node -p "require('./node_modules/@martynovs/typespec-rust-api/package.json').version")
[ "$compiler" = "$(<"$root/just/deps/typespec.version")" ] || { echo "TypeSpec compiler $compiler does not match the pin" >&2; exit 1; }
[ "$emitter" = "$(<"$root/just/deps/typespec-rust-api.version")" ] || { echo "TypeSpec emitter $emitter does not match the pin" >&2; exit 1; }
echo "Node $(node --version); TypeSpec $compiler; @martynovs/typespec-rust-api $emitter; $(rustfmt --version)"
if [ -n "${MISE_DATA_DIR:-}" ]; then
    # The job entry already put the locked tools on PATH.
    tsp_cmd=(tsp)
else
    tsp_cmd=(npx --no-install tsp)
fi
"${tsp_cmd[@]}" compile client
"${tsp_cmd[@]}" compile runner
"${tsp_cmd[@]}" compile peer
rustfmt --edition 2024 --config style_edition=2021 \
    "$root/crates/wrq-api/src/generated/api/"{types,axum,client}.rs \
    "$root/crates/wrq-api/src/generated/"{runner,peer}/{types,client,irpc}.rs
node "$root/just/scripts/gen-ui-client.mjs"
