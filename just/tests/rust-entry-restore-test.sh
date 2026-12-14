#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-entry-restore-XXXXXX")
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
bash "$work/installer" > "$work/cold.log" 2>&1
parent="$TEST_ROOT/mise/data/installs/rust"
[[ -f $parent/.wrq-manifest ]] || { echo 'verified Rust install did not write manifest' >&2; exit 1; }
grep -Fx "dir$(printf '\t')1.99.1$(printf '\t')$TEST_ROOT/cargo/bin" "$parent/.wrq-manifest" >/dev/null || { echo 'manifest missing directory bin target' >&2; exit 1; }
ln -s 1.99.1 "$parent/latest"
bash "$work/installer" > "$work/directory-record.log" 2>&1
touch env-removes-directory
if bash "$work/installer" > "$work/directory-removed.log" 2>&1; then echo 'failed mise accepted' >&2; exit 1; fi
[[ -x $parent/1.99.1/bin/cargo && -x $parent/latest/bin/cargo ]]
grep -F 'healed Rust directory entry 1.99.1' "$work/directory-removed.log" >/dev/null
rm env-removes-directory
rm -rf "$parent/1.99.1" "$parent/latest"
bash "$work/installer" > "$work/directory-start.log" 2>&1
grep -F 'healed Rust directory entry 1.99.1' "$work/directory-start.log" >/dev/null
[[ -x $parent/1.99.1/bin/cargo && -x $parent/latest/bin/cargo ]]
rm "$parent/latest"
# Simulate entries lost when an earlier installer was killed, before any mise call.
printf '1.99.1\t%s\t%s\n' "$TEST_ROOT/cargo/bin" "$TEST_ROOT/cargo/bin" > "$parent/.wrq-manifest"
rm -rf "$parent/1.99.1"
bash "$work/installer" > "$work/heal.log" 2>&1
[[ -e $parent/1.99.1 ]] || { echo 'startup did not heal Rust entry' >&2; exit 1; }
grep -F 'healed Rust entry 1.99.1' "$work/heal.log" >/dev/null
before=$(stat -c %i "$parent/1.99.1")
bash "$work/installer" > "$work/healthy.log" 2>&1
[[ $(stat -c %i "$parent/1.99.1") == "$before" ]]
if grep -F 'healed Rust entry' "$work/healthy.log"; then echo 'healthy entry was healed' >&2; exit 1; fi
# Even the first command substitution must restore entries before subsequent probes.
touch env-removes-rust
bash "$work/installer" > "$work/guard.log" 2>&1
[[ -e $parent/1.99.1 ]] || { echo 'mise env did not restore Rust entry' >&2; exit 1; }
grep -F 'previous Rust entries restored' "$work/guard.log" >/dev/null
rm env-removes-rust
# Every executable invocation is guarded, including command substitutions.
if grep -nE '(^[[:space:]]*|\$\(|; then |; else |&& |if )mise (env|config|ls|exec|install)( |$)' "$work/installer"; then
    echo 'bare mise invocation' >&2; exit 1
fi
rm -rf "$parent/1.99.1"
ln -s "$TEST_ROOT/cargo/bin" "$parent/1.99.1"
for name in 1 1.99 latest; do ln -s 1.99.1 "$parent/$name"; done
# Another project's toolchain is not listed in this project's lock.
ln -s 1.99.1-x86_64-unknown-linux-gnu "$TEST_ROOT/rustup/toolchains/1.98.0-x86_64-unknown-linux-gnu"
ln -s "$TEST_ROOT/cargo/bin" "$parent/1.98.0"
ln -s 1.98.0 "$parent/1.98"
printf '[[tools.node]]\nversion = "22.14.0"\n' >> mise.lock
touch with-node remove-rust-entries fail-node
if bash "$work/installer" > "$work/fail.log" 2>&1; then echo 'failed download accepted' >&2; exit 1; fi
for name in 1 1.99 latest 1.99.1 1.98 1.98.0; do [[ -L $parent/$name && -e $parent/$name ]] || { echo "missing $name after failure" >&2; exit 1; }; done
grep -E 'previous.*(kept|restored)' "$work/fail.log" >/dev/null
echo 'failed download restores Rust links passed'
# A marker left by a killed installer is safe to clear only under the flock.
touch "$TEST_ROOT/.install-active"
rm fail-node remove-rust-entries
touch replace-latest remove-other-rust
ln -s "$TEST_ROOT/missing" "$parent/broken"
mkdir -p "$TEST_ROOT/not-rust"
ln -s "$TEST_ROOT/not-rust" "$parent/unusable"
bash "$work/installer" > "$work/success.log" 2>&1
grep -F 'cleared stale install marker' "$work/success.log" >/dev/null
for name in 1.99.1 1.98.0; do
    grep -Fx "$name$(printf '\t')$TEST_ROOT/cargo/bin$(printf '\t')$TEST_ROOT/cargo/bin" "$parent/.wrq-manifest" >/dev/null || { echo "manifest missing $name or resolved target" >&2; exit 1; }
done
if grep -Eq '^(broken|unusable)[[:space:]]' "$parent/.wrq-manifest"; then echo 'manifest contains unusable entry' >&2; exit 1; fi
rm remove-other-rust "$parent/broken" "$parent/unusable"
cp "$parent/.wrq-manifest" "$work/manifest-before"
touch broken-exec
if bash "$work/installer" > "$work/verification-fail.log" 2>&1; then echo 'failed verification accepted' >&2; exit 1; fi
cmp "$work/manifest-before" "$parent/.wrq-manifest" || { echo 'failed verification changed manifest' >&2; exit 1; }
rm broken-exec
[[ ! -e $TEST_ROOT/.install-active && $(readlink "$parent/latest") == 1.99 ]]
for name in 1 1.99 latest 1.99.1 1.98 1.98.0; do [[ -L $parent/$name && -e $parent/$name ]]; done
echo 'stale marker cleared and successful install keeps links passed'
rm -rf "$TEST_ROOT/mise/data/installs/node/22.14.0" node-installed
touch remove-rust-entries
mkfifo deleted proceed
bash "$work/installer" > "$work/term.log" 2>&1 &
installer=$!
read -r _ < deleted
kill -TERM "$installer"
printf 'continue\n' > proceed
if wait "$installer"; then echo 'interrupted install succeeded' >&2; exit 1; fi
for name in 1 1.99 latest 1.99.1 1.98 1.98.0; do [[ -L $parent/$name && -e $parent/$name ]] || { echo "missing $name after TERM" >&2; exit 1; }; done
grep -F 'previous Rust entries restored' "$work/term.log" >/dev/null
echo 'TERM restores Rust links passed'
# A project without Rust must also restore other projects' links after success.
rm -rf "$TEST_ROOT/mise/data/installs/node/22.14.0" node-installed
rm deleted proceed replace-latest
printf '[[tools.node]]\nversion = "22.14.0"\n' > mise.lock
bash "$work/installer" > "$work/node-only.log" 2>&1
for name in 1 1.99 latest 1.99.1 1.98 1.98.0; do [[ -L $parent/$name && -e $parent/$name ]] || { echo "missing $name after successful Node install" >&2; exit 1; }; done
echo 'successful Node install restores other projects Rust links passed'
rm -rf "$TEST_ROOT/mise/data/installs/node/22.14.0" node-installed
touch remove-cargo
if bash "$work/installer" > "$work/unusable.log" 2>&1; then echo 'unrestorable links accepted' >&2; exit 1; else status=$?; fi
[[ $status == 70 ]]
grep -F 'not all previous Rust entries could be restored' "$work/unusable.log" >/dev/null
echo 'successful install fails if Rust links cannot be restored passed'
