#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/job-entry-heal-XXXXXX")
trap 'rm -rf "$work"' EXIT
parent="$work/tools/projects/default/mise/data/installs/rust"
mkdir -p "$work/bin" "$parent" "$work/toolchain/bin"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-{exec,install} "$work/wrq-tools-env" "$work/bin/"
printf '#!/bin/sh\nprintf "cargo ran: %%s\\n" "$*"\n' > "$work/toolchain/bin/cargo"
printf '%s\n' '#!/usr/bin/env bash' 'source "$TEST_MISE_PREFLIGHT"' 'if [[ $* == "env --json-extended" ]]; then echo "{}"; exit; fi' '[[ $1 == exec && $2 == -- ]]' 'shift 2' 'export PATH="$MISE_DATA_DIR/installs/rust/latest/bin:$PATH"' 'if [[ ${REMOVE_AFTER_MISE:-0} == 1 ]]; then rm -rf "$MISE_DATA_DIR/installs/rust/1.99.1"; fi' 'exec "$@"' > "$work/bin/mise"
chmod +x "$work/bin/"* "$work/toolchain/bin/cargo"
unset MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
unset MISE_DATA_DIR WRQ_TOOLS_COMPLETE_DIR
export PATH="$work/bin:$PATH"
cargo_job() {
    wrq-tools-exec mise exec -- bash -ec 'wrq-tools-install --heal-only; exec cargo metadata --locked'
}
printf 'dir\t1.99.1\t%s\nlatest\t1.99.1\t%s\n' "$work/toolchain/bin" "$work/toolchain" > "$parent/.wrq-manifest"
ln -s "$work/gone" "$parent/latest"
REMOVE_AFTER_MISE=1 cargo_job > "$work/missing.log" 2>&1
grep -F 'healed Rust directory entry 1.99.1' "$work/missing.log" >/dev/null
grep -F 'cargo ran: metadata --locked' "$work/missing.log" >/dev/null
before=$(stat -c '%i %Y' "$parent/1.99.1")
printf 'preserve lock contents' > "$work/tools/projects/default/.install.lock"
cargo_job > "$work/healthy.log" 2>&1
[[ $(stat -c '%i %Y' "$parent/1.99.1") == "$before" && $(<"$work/tools/projects/default/.install.lock") == 'preserve lock contents' ]]
! grep -F 'healed Rust' "$work/healthy.log"
rm "$parent/.wrq-manifest" "$parent/latest"
wrq-tools-exec bash -c 'printf "job ran\n"' > "$work/no-manifest.log" 2>&1
[[ ! -e $parent/latest ]]
grep -F 'job ran' "$work/no-manifest.log" >/dev/null
printf 'gone\t%s\t%s\n' "$work/gone" "$work/gone" > "$parent/.wrq-manifest"
wrq-tools-exec bash -c 'printf "job ran\n"' > "$work/unhealable.log" 2>&1
grep -F 'cannot heal Rust entry gone' "$work/unhealable.log" >/dev/null
grep -F 'job ran' "$work/unhealable.log" >/dev/null
echo 'shared job entry heals Rust before cargo'
