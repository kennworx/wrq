#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-concurrent-XXXXXX")
first= second=
cleanup() {
    [[ -z $first ]] || kill "$first" 2>/dev/null || :
    [[ -z $second ]] || kill "$second" 2>/dev/null || :
    rm -rf "$work"
}
trap cleanup EXIT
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
entry="$TEST_ROOT/mise/data/installs/rust/1.99.1"
mkdir -p "$TEST_ROOT/mise/cache/rust/1.99.1"
touch "$TEST_ROOT/mise/cache/rust/1.99.1/incomplete"
rm "$TEST_ROOT/.wrq-complete/rust-rustfmt-1.99.1"
printf '[[tools.node]]\nversion = "22.14.0"\n' >> mise.lock
touch with-node
mkfifo install-ready install-continue
bash "$work/installer" > "$work/first.log" 2>&1 & first=$!
read -r _ < install-ready
bash "$work/installer" > "$work/second.log" 2>&1 & second=$!
missing=0
for ((i=0; i<20; i++)); do
    [[ -x $entry/bin/cargo ]] && mise ls --json | jq -e '.rust[0].installed == true' >/dev/null || missing=1
    sleep 0.005
done
for ((i=0; i<200; i++)); do
    grep -q 'waiting for install lock' "$work/second.log" && break
    sleep 0.01
done
grep -q 'waiting for install lock' "$work/second.log"
printf 'continue\n' > install-continue
rm install-ready install-continue
wait "$first"; first=
wait "$second"; second=
awk -v entry="$entry" '
    /waiting for install lock/ { waited = 1 }
    waited && index($0, "checking Rust entry " entry " after acquiring the install lock") { checked = 1 }
    /installing locked tools/ { installed = 1 }
    END { exit !(checked && !installed) }
' "$work/second.log"
if (( missing )); then echo 'locked Rust disappeared during reinstall' >&2; exit 1; fi
printf 'a_job_starting_during_a_reinstall_never_sees_the_locked_tool_missing passed\n'
# Change the entry while the second installer waits; its warm check must run after flock.
exec 8>"$TEST_VOLUME/projects/${WRQ_TOOLS_PROJECT-default}/.install.lock"
flock 8
bash "$work/installer" > "$work/waiter.log" 2>&1 & second=$!
for ((i=0; i<200; i++)); do
    grep -q 'waiting for install lock' "$work/waiter.log" && break
    sleep 0.01
done
grep -q 'waiting for install lock' "$work/waiter.log"
rm -rf "$entry"
flock -u 8
wait "$second"; second=
[[ -x $entry/bin/cargo ]] || { echo 'waiter did not heal the directory entry' >&2; exit 1; }
grep -F 'healed Rust directory entry 1.99.1' "$work/waiter.log" >/dev/null
printf 'a_job_that_waited_for_the_lock_heals_the_missing_directory passed\n'
# Kill the installer mid-install after a partial toolchain is left on the volume.
rm -rf "$TEST_ROOT/mise/data/installs/node/22.14.0" node-installed
mkfifo install-ready install-continue
bash "$work/installer" > "$work/killed.log" 2>&1 & first=$!
read -r _ < install-ready
rm "$TEST_ROOT/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu/bin/rustfmt"
kill -KILL "$first"
printf 'continue\n' > install-continue
wait "$first" 2>/dev/null && exit 1; first=
rm install-ready install-continue
if bash "$work/installer" > "$work/after-kill.log" 2>&1; then echo 'accepted partial Rust after SIGKILL' >&2; exit 1; else [[ $? == 70 ]]; fi
grep -F 'cleared stale install marker' "$work/after-kill.log"
grep -F 'rust@1.99.1-x86_64-unknown-linux-gnu: rustfmt missing or unusable' "$work/after-kill.log"
