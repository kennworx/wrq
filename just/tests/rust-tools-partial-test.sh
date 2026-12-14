#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-partial-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-install "$work/installer"
cp just/tests/rust-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960 WRQ_TOOLS_RETRY_DELAY_SCALE=0
cd "$work/project"
printf '[[tools.rust]]\nversion = "1.99.1"\n[tools.rust.options]\ncomponents = "clippy,rustfmt,llvm-tools-preview"\n' > mise.lock
nightly=nightly-2026-11-23
host=x86_64-unknown-linux-gnu
base="$TEST_ROOT/rustup/toolchains/$nightly-$host"
parent="$TEST_ROOT/mise/data/installs/rust"
printf '[[tools.rust]]\nversion = "%s"\n[tools.rust.options]\ncomponents = "miri,rust-src"\nprofile = "minimal"\n' "$nightly" >> mise.lock
printf '%s\n' '#!/usr/bin/env bash' 'set -eu' '[[ $* == "component add --toolchain nightly-2026-11-23-x86_64-unknown-linux-gnu rustfmt" ]]' 'if flock -n "$TEST_VOLUME/.install.lock" true; then exit 1; fi' 'bin="$TEST_ROOT/rustup/toolchains/$4/bin"' 'printf "#!/bin/sh\necho \"rustfmt 1.10.0-nightly (137d1d4945 2026-11-22)\"\n" > "$bin/rustfmt"' 'cp "$bin/rustfmt" "$bin/cargo-fmt"' 'chmod +x "$bin/rustfmt" "$bin/cargo-fmt"' > add-component
chmod +x add-component
bash "$work/installer" || { echo 'cold nightly install failed' >&2; exit 1; }
[[ -f $TEST_ROOT/.wrq-complete/rust-rustfmt-$nightly ]]
mv "$base/bin/rustfmt" "$work/rustfmt"
# Mise's listing has only stable; the nightly is selected explicitly by recipes.
if bash "$work/installer" > "$work/partial.log" 2>&1; then echo 'accepted marked-complete nightly without rustfmt' >&2; exit 1; else [[ $? == 70 ]]; fi
grep -F "rust@$nightly-$host: rustfmt" "$work/partial.log"
[[ ! -f $TEST_ROOT/.wrq-complete/rust-rustfmt-$nightly && ! -e $base/bin/rustfmt ]]
mv "$work/rustfmt" "$base/bin/rustfmt"
mv "$base/bin/cargo-fmt" "$work/cargo-fmt"
printf '#!/bin/sh\nexit 2\n' > "$base/bin/cargo-fmt"
chmod +x "$base/bin/cargo-fmt"
if bash "$work/installer" > "$work/cargo-fmt.log" 2>&1; then echo 'accepted broken nightly cargo-fmt' >&2; exit 1; else [[ $? == 70 ]]; fi
grep -F "rust@$nightly-$host: rustfmt" "$work/cargo-fmt.log"
mv "$work/cargo-fmt" "$base/bin/cargo-fmt"
printf 'targets = "wasm32-wasip1"\n' >> mise.lock
if bash "$work/installer" > "$work/target.log" 2>&1; then echo 'accepted missing locked Rust target' >&2; exit 1; else [[ $? == 70 ]]; fi
grep -F "rust@$nightly-$host: target wasm32-wasip1" "$work/target.log"
mkdir -p "$base/lib/rustlib/wasm32-wasip1/lib"
touch "$base/lib/rustlib/wasm32-wasip1/lib/libcore-fake.rlib"
bash "$work/installer"
[[ -f $TEST_ROOT/.wrq-complete/rust-rustfmt-$nightly ]]
[[ $(<installs) == $'rust@1.99.1\nrust@nightly-2026-11-23' ]]
# A missing alias target is rebuilt from the verified toolchain, not a stale bin path.
ln -s "$nightly" "$parent/nightly"
bash "$work/installer"
rm -rf "$parent/$nightly" "$parent/nightly"
# Simulate a toolchain that moved while the manifest still points at its old bin.
awk -v version="$nightly" '$1 == "dir" && $2 == version { $3 = "/missing/bin"; OFS="\t"; $1=$1 } { print }' "$parent/.wrq-manifest" > "$work/manifest"
mv "$work/manifest" "$parent/.wrq-manifest"
bash "$work/installer"
[[ -x $parent/nightly/bin/cargo && $(readlink "$parent/nightly") == "$nightly" ]]
# Heal a chain through shared rustup proxies with a different caller toolchain.
ln -s 1.99.1 "$parent/1.99"
ln -s 1.99 "$parent/latest"
bash "$work/installer"
rm "$parent/latest"
RUSTUP_TOOLCHAIN=nightly-missing bash "$work/installer" --heal-only
[[ -e $parent/latest ]]
# An unrelated project must remember both unusable and missing entries.
mv "$base/bin" "$work/nightly-bin"
cp mise.lock "$work/full.lock"
head -n 4 "$work/full.lock" > mise.lock
for state in unusable missing; do
    if [[ $state == missing ]]; then rm -rf "$parent/$nightly" "$parent/nightly"; fi
    bash "$work/installer"
    grep -F $'nightly\tnightly-2026-11-23\t' "$parent/.wrq-manifest" || { echo "lost $state alias record" >&2; exit 1; }
    grep -F $'dir\tnightly-2026-11-23\t' "$parent/.wrq-manifest"
done
mv "$work/nightly-bin" "$base/bin"
mv "$work/full.lock" mise.lock
bash "$work/installer"
[[ -e $parent/nightly ]]
echo 'all locked Rust toolchains and targets verified; missing aliases restored'
