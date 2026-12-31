#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-record-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/project"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-install "$work/installer"
cp just/tests/rust-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
printf '[[tools.rust]]\nversion = "1.99.1"\n[tools.rust.options]\ncomponents = "clippy,rustfmt,llvm-tools-preview"\n' > "$work/project/mise.lock"
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export PATH="$work/bin:$PATH" TEST_ROOT="$work/tools/projects/default" TEST_PROJECT="$work/project" WRQ_TOOLS_MAX_BYTES=42949672960 WRQ_TOOLS_RETRY_DELAY_SCALE=0 REQUIRE_PROBE_LOCK=1
cd "$work/project"
# A fresh install with a failed probe never publishes a record.
touch broken-exec
if bash "$work/installer" > "$work/fresh.log" 2>&1; then echo 'failed fresh probe accepted' >&2; exit 1; else test "$?" = 70; fi
# r[verify jobs.tools-verification]
grep -F 'mise exec -- cargo --version' "$work/fresh.log" >/dev/null
for part in rustc cargo clippy rustfmt llvm-cov llvm-profdata; do test ! -f "$TEST_ROOT/.wrq-complete/rust-$part-1.99.1"; done
rm broken-exec
bash "$work/installer" > "$work/install.log" 2>&1
# A valid record is trusted without reinstalling.
count=$(wc -l < installs)
bash "$work/installer" > "$work/warm.log" 2>&1
test "$(wc -l < installs)" = "$count"
# An effective fallback must not be accepted or destroy the verified locked toolchain.
for pair in wrong-effective:cargo wrong-fmt:fmt wrong-clippy:clippy; do
    marker=${pair%%:*}; tool=${pair#*:}
    touch "$marker"
    before=0; [[ ! -f uninstalls ]] || before=$(wc -l < uninstalls)
    installs_before=$(wc -l < installs)
    if bash "$work/installer" > "$work/fallback.log" 2>&1; then echo "wrong effective $tool accepted" >&2; exit 1; fi
    after=0; [[ ! -f uninstalls ]] || after=$(wc -l < uninstalls)
    [[ $before == "$after" ]] || { echo 'verified toolchain was uninstalled for fallback' >&2; exit 1; }
    [[ $(wc -l < installs) == "$installs_before" ]] || { echo 'mise install ran for fallback' >&2; exit 1; }
    grep -F "effective $tool" "$work/fallback.log" >/dev/null
    rm "$marker"
done
# A failed effective probe preserves the complete toolchain and its records.
touch broken-exec
if bash "$work/installer" > "$work/repair.log" 2>&1; then echo 'failed probe accepted' >&2; exit 1; fi
# r[verify jobs.tools-verification]
grep -F 'wrq-tools-install: refusing to repair' "$work/repair.log" >/dev/null
grep -F 'mise exec -- cargo --version' "$work/repair.log" >/dev/null
grep -F 'cargo execution diagnostic' "$work/repair.log" >/dev/null
for part in rustc cargo clippy rustfmt llvm-cov llvm-profdata; do test -f "$TEST_ROOT/.wrq-complete/rust-$part-1.99.1"; done
# A cold Node row must not cause repair of a complete Rust toolchain.
printf '[[tools.node]]\nversion = "22.14.0"\n' >> mise.lock
touch broken-exec failall
if bash "$work/installer" > "$work/mixed.log" 2>&1; then echo 'failed mixed install accepted' >&2; exit 1; fi
grep -F 'cargo execution diagnostic' "$work/mixed.log" >/dev/null
for part in rustc cargo clippy rustfmt llvm-cov llvm-profdata; do test -f "$TEST_ROOT/.wrq-complete/rust-$part-1.99.1"; done
printf 'Rust record verification: 4 cases passed\n'
