#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-stage-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-install "$work/installer"
cp just/tests/rust-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
printf '[[tools.rust]]\nversion = "1.99.1"\n[tools.rust.options]\ncomponents = "clippy,rustfmt,llvm-tools-preview"\n' > "$work/project/mise.lock"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960 WRQ_TOOLS_RETRY_DELAY_SCALE=0
cd "$work/project"
bash "$work/installer" > "$work/cold.log" 2>&1
parent="$TEST_ROOT/mise/data/installs/rust"
old="$parent/.staged-$$-old"; locked="$parent/.staged-2-locked"; young="$parent/.staged-2-young"; touched="$parent/.staged-2-touched"; complete="$parent/.staged-2-complete"; legacy="$parent/.staged-2-legacy"; published="$parent/.staged-2-published"; relative="$parent/.staged-2-relative"
mkdir -p "$old" "$locked" "$young" "$touched" "$complete" "$legacy" "$published" "$relative"
for stage in "$old" "$locked" "$young" "$touched" "$complete" "$published" "$relative"; do touch "$stage/.wrq-incomplete" "$stage/.lock"; done
touch "$touched/file"
touch "$complete/.wrq-complete"
ln -s "$published" "$parent/9.9.9"
ln -s "./${relative##*/}" "$parent/9.9.8"
exec 8>"$locked/.lock"; flock 8
for stage in "$old" "$locked" "$touched" "$complete" "$legacy" "$published" "$relative"; do find "$stage" -exec touch -d '2 hours ago' {} +; done
touch "$touched/file"
bash "$work/installer" > "$work/cleanup.log" 2>&1
test ! -e "$old" || { echo 'old incomplete stage with live PID kept' >&2; exit 1; }
for stage in "$locked" "$young" "$touched" "$complete" "$legacy" "$published" "$relative"; do test -d "$stage" || { echo "stage removed: $stage" >&2; exit 1; }; done
grep -F "$complete" "$work/cleanup.log" >/dev/null
grep -F "$legacy" "$work/cleanup.log" >/dev/null
test -x "$parent/1.99.1/bin/cargo"
echo 'aged incomplete, locked, young, completed, legacy and published stages checked'
