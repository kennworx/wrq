#!/usr/bin/env bash
set -euo pipefail
root=$(pwd)
work="$root/tmp/api-tools-test"
rm -rf "$work"
mkdir -p "$work/project/just/scripts" "$work/project/just/deps" "$work/project/crates/wrq-api/src/generated/api" "$work/bin" "$work/global" "$work/volume"
cp just/scripts/{api.sh,project-tools.sh,openspec-check.sh} "$work/project/just/scripts/"
cat > "$work/project/just/scripts/gen-ui-client.mjs" <<'EOF'
import fs from 'node:fs';
import path from 'node:path';
const root = path.resolve(path.dirname(new URL(import.meta.url).pathname), '../..');
fs.mkdirSync(path.join(root, 'ui/src/api/generated'), { recursive: true });
fs.writeFileSync(path.join(root, 'ui/src/api/generated/apiClient.ts'), 'export const apiClientFixture = true;\n');
EOF
mkdir -p "$work/project/tmp" "$work/project/contracts/client" "$work/project/contracts/runner" "$work/project/contracts/peer"
cp just/deps/typespec{,-http,-rust-api}.version "$work/project/just/deps/"
for item in '@typespec/compiler:typespec' '@typespec/http:typespec-http' '@martynovs/typespec-rust-api:typespec-rust-api'; do
    package=${item%:*}; pin=${item#*:}; version=$(<"just/deps/$pin.version")
    global="$work/global/$package"; prefix="$work/volume/$pin"; target="$prefix/lib/node_modules/$package"
    mkdir -p "$global" "$target" "$prefix/bin"
    printf '{"name":"%s","version":"%s"}\n' "$package" "$version" | tee "$global/package.json" > "$target/package.json"
done
cat > "$work/bin/npm" <<'EOF'
#!/usr/bin/env bash
[ -z "${MISE_DATA_DIR:-}" ] || { echo 'global npm root unavailable in volume layout' >&2; exit 1; }
printf '%s\n' "$TEST_WORK/global"
EOF
cat > "$work/bin/npx" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
case "$*" in
    '--no-install tsp compile runner') target=runner ;;
    '--no-install tsp compile peer')
        target=peer
        node -e 'require("./node_modules/@martynovs/typespec-rust-api/package.json")'
        ;;
esac
if [ -n "${target:-}" ]; then
    mkdir -p "../crates/wrq-api/src/generated/$target"
    for file in types client irpc; do
        cp ../crates/wrq-api/src/generated/api/types.rs "../crates/wrq-api/src/generated/$target/$file.rs"
    done
    exit 0
fi
[ "$*" = '--no-install tsp compile client' ] || exit 1
node -e 'for (const n of ["@typespec/compiler", "@typespec/http", "@martynovs/typespec-rust-api"]) console.log(require("./node_modules/"+n+"/package.json").name)' > ../crates/wrq-api/src/generated/api/types.rs
cp ../crates/wrq-api/src/generated/api/types.rs ../crates/wrq-api/src/generated/api/axum.rs
cp ../crates/wrq-api/src/generated/api/types.rs ../crates/wrq-api/src/generated/api/client.rs
EOF
cat > "$work/bin/mise" <<'EOF'
#!/usr/bin/env bash
if [ "$*" = 'ls --json' ]; then
  jq -n --arg w "$TEST_WORK/volume" '{"npm:@typespec/compiler":[{"active":true,"install_path":($w+"/typespec")}],"npm:@typespec/http":[{"active":true,"install_path":($w+"/typespec-http")}],"npm:@martynovs/typespec-rust-api":[{"active":true,"install_path":($w+"/typespec-rust-api")}],"npm:@fission-ai/openspec":[{"active":true,"install_path":($w+"/openspec")}]}'
elif [ "$*" = 'exec -- tsp compile client' ]; then
  echo 'unexpected second mise activation for TypeSpec' >&2; exit 1
elif [ "$*" = 'exec -- openspec validate --all --strict --json' ]; then
  echo 'unexpected Rust activation for OpenSpec' >&2; exit 1
else
  echo "unexpected mise call: $*" >&2; exit 1
fi
EOF
cat > "$work/bin/tsp" <<'EOF'
#!/usr/bin/env bash
exec npx --no-install tsp "$@"
EOF
cat > "$work/bin/openspec" <<'EOF'
#!/usr/bin/env bash
[ "$*" = 'validate --all --strict --json' ] || exit 1
printf '%s\n' '{"summary":{"totals":{"items":1,"failed":0}},"items":[]}'
EOF
cat > "$work/bin/rustfmt" <<'EOF'
#!/usr/bin/env bash
if [ "${1-}" = --version ]; then echo 'rustfmt fixture'; fi
EOF
cat > "$work/bin/cargo" <<'EOF'
#!/usr/bin/env bash
printf 'openapi fixture\n'
EOF
chmod +x "$work/bin/"*
export TEST_WORK="$work" PATH="$work/bin:$PATH"
unset MISE_DATA_DIR
(cd "$work/project" && bash just/scripts/api.sh) > "$work/global.log"
test -f "$work/project/crates/wrq-api/src/generated/peer/irpc.rs"
test ! -e "$work/project/contracts/node_modules"
cp -r "$work/project/crates/wrq-api/src/generated" "$work/expected"
cp "$work/project/ui/src/api/generated/apiClient.ts" "$work/expected.ts"
for layout in lib/node_modules node_modules; do
    if [ "$layout" = node_modules ]; then
        for prefix in "$work/volume/"*; do
            mv "$prefix/lib/node_modules" "$prefix/node_modules"
        done
        # An incomplete legacy directory must not hide a complete aube install.
        mkdir -p "$work/volume/typespec-http/lib/node_modules/@typespec/http"
    fi
    (cd "$work/project" && MISE_DATA_DIR="$work/volume" bash just/scripts/api.sh) > "$work/volume-${layout//\//-}.log"
    diff -r "$work/expected" "$work/project/crates/wrq-api/src/generated"
    cmp "$work/expected.ts" "$work/project/ui/src/api/generated/apiClient.ts"
    test ! -e "$work/project/contracts/node_modules"
    test ! -e "$work/project/contracts/node_modules"
done
(cd "$work/project" && MISE_DATA_DIR="$work/volume" bash just/scripts/openspec-check.sh) > "$work/openspec.log"
grep -F '1' "$work/openspec.log" >/dev/null
http="$work/volume/typespec-http"
rm "$http/node_modules/@typespec/http/package.json"
if (cd "$work/project" && MISE_DATA_DIR="$work/volume" bash just/scripts/api.sh) > "$work/missing.log" 2>&1; then
    echo 'missing package accepted' >&2; exit 1
fi
grep -F 'missing @typespec/http' "$work/missing.log" >/dev/null
for layout in lib/node_modules node_modules; do
    grep -F " $http/$layout/@typespec/http/package.json" "$work/missing.log" >/dev/null
done
test ! -e "$work/project/contracts/node_modules"
echo 'api-tools-test: global, npm and aube layouts produce identical output; openspec uses PATH without mise'
