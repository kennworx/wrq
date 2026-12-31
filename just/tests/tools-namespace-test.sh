#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/tools-namespace-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/tools/cargo/bin" "$work/tools/mise/data/installs/rust"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-{exec,install} "$work/wrq-tools-env" "$work/bin/"
cp just/tests/rust-tools-fake-mise.sh "$work/bin/mise"
chmod +x "$work/bin/mise"
ln -s "$work/tools/cargo/bin" "$work/tools/mise/data/installs/rust/1.99.1"
printf '#!/bin/sh\necho legacy\n' > "$work/tools/cargo/bin/cargo"
chmod +x "$work/tools/cargo/bin/cargo"
export PATH="$work/bin:$PATH" TEST_VOLUME="$work/tools" WRQ_TOOLS_MAX_BYTES=42949672960
unset WRQ_TOOLS_PROJECT MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME WRQ_TOOLS_COMPLETE_DIR
unset PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export TEST_PROJECT="$work" WRQ_TOOLS_RETRY_DELAY_SCALE=0 TEST_COMPONENT_SET=1

WRQ_TOOLS_PROJECT=wrq wrq-tools-exec bash -ec 'test "$MISE_DATA_DIR" = "$TEST_VOLUME/projects/wrq/mise/data"'
WRQ_TOOLS_PROJECT=demo bash -ec 'exec wrq-tools-exec bash -ec '\''test "$RUSTUP_HOME" = "$TEST_VOLUME/projects/demo/rustup"'\'''
# r[verify jobs.tools-selector]
wrq-tools-exec bash -ec 'test "$CARGO_HOME" = "$TEST_VOLUME/projects/default/cargo"'
refuses() {
    local status=0
    "$@" >"$work/refused.log" 2>&1 || status=$?
    if [[ $status != 64 ]]; then
        printf 'expected exit 64, got %s (%s)\n' "$status" "$*" >&2
        head -20 "$work/refused.log" >&2
        return 1
    fi
}
for project in '' . .. /a a/b Upper _a $(printf 'x%.0s' {1..65}); do
    # r[verify jobs.tools-selector]
    refuses env WRQ_TOOLS_PROJECT="$project" wrq-tools-exec true
    refuses env WRQ_TOOLS_PROJECT="$project" wrq-tools-install
done
refuses env WRQ_TOOLS_PROJECT=wrq CARGO_HOME="$work/tools/cargo" wrq-tools-exec true
# r[verify jobs.tools-paths]
refuses env WRQ_TOOLS_PROJECT=wrq PATH="$work/tools/projects/demo/cargo/bin:$PATH" wrq-tools-exec true
# r[verify jobs.tools-paths]
refuses env WRQ_TOOLS_PROJECT=wrq TEST_MISE_OVERRIDE=CARGO_HOME wrq-tools-install
refuses env WRQ_TOOLS_PROJECT=wrq TEST_MISE_OVERRIDE=PATH wrq-tools-exec true
for bad_timeout in 0 -1 abc 01; do
    refuses env WRQ_TOOLS_PROJECT=wrq WRQ_TOOLS_LOCK_TIMEOUT_SECS="$bad_timeout" wrq-tools-install
    refuses env WRQ_TOOLS_PROJECT=wrq WRQ_TOOLS_INSTALL_TIMEOUT_SECS="$bad_timeout" wrq-tools-install
done
ln -s "$work/tools/mise" "$work/tools/projects/default/mise"
refuses wrq-tools-exec true
rm "$work/tools/projects/default/mise"

for project in wrq demo; do
    mkdir "$work/$project"
    component=clippy; [[ $project != demo ]] || component=rustfmt
    printf '[[tools.rust]]\nversion = "1.99.1"\n[tools.rust.options]\ncomponents = "%s"\n' "$component" > "$work/$project/mise.lock"
done
run() (
    export WRQ_TOOLS_PROJECT=$1 TEST_PROJECT="$work/$1" TEST_ROOT="$TEST_VOLUME/projects/$1"
    shift
    cd "$TEST_PROJECT"
    exec wrq-tools-exec "$@"
)
size() { du -sb "$1" | cut -f1; }
run wrq wrq-tools-install
wrq="$TEST_VOLUME/projects/wrq" demo="$TEST_VOLUME/projects/demo"
wrq_bytes=$(size "$wrq")
mkdir -p "$wrq/mise/data/installs/rust/.staged-99999999-incomplete"
touch "$wrq/mise/data/installs/rust/.staged-99999999-incomplete/"{.lock,.wrq-incomplete}
touch -t 200001010000 "$wrq/mise/data/installs/rust/.staged-99999999-incomplete"{,/.lock,/.wrq-incomplete}
ln -s "$wrq/mise/data/installs/rust/.staged-99999999-incomplete" "$wrq/mise/data/installs/rust/referenced"
printf untouched > "$wrq/sentinel"
# Pause the demo cold install inside fake mise, with the demo namespace lock still held.
# The active wrq reader must exercise its public mise/Cargo path before release.
pids=()
mkfifo "$work/ready" "$work/wrq-go" "$work/demo-go" "$work/install-go"
exec 6<>"$work/install-go" 7<>"$work/ready" 8<>"$work/wrq-go" 9<>"$work/demo-go"
finish_readers() {
    printf 'finish\n' >&8
    printf 'finish\n' >&9
}
trap 'printf "proceed\n" >&6; finish_readers; for pid in "${pids[@]}"; do wait "$pid" || :; done; rm -rf "$work"' EXIT
expect_ready() {
    local ready
    if ! read -r -t 5 ready <&7 || [[ $ready != "$1" ]]; then
        printf 'expected %s, got %s\n' "$1" "${ready:-no signal}" >&2
        return 1
    fi
}
reader() {
    run "$1" bash -ec '
        export MISE_AUTO_INSTALL=false MISE_NOT_FOUND_AUTO_INSTALL=false RUSTUP_AUTO_INSTALL=0
        probe() {
            local version status=0
            version=$(mise exec -- cargo "$1" --version)
            [[ $version == "$2 "* ]]
            mise exec -- cargo "$3" --version >/dev/null 2>&1 || status=$?
            [[ $status == 127 ]] || { echo "expected missing component $3, got exit $status" >&2; return 1; }
        }
        probe "$@"
        printf "%s\n" "$WRQ_TOOLS_PROJECT" >&7
        while read -r -t 30 action; do
            probe "$@"
            if [[ $action == finish ]]; then exit 0; fi
            printf "%s\n" "$WRQ_TOOLS_PROJECT" >&7
        done
        exit 1
    ' fixture "${@:2}"
}
reader wrq clippy clippy fmt <&8 &
pids+=("$!")
expect_ready wrq
TEST_PAUSE_COMPONENT_INSTALL=1 run demo wrq-tools-install &
installer=$!
pids+=("$installer")
expect_ready installing
if flock -n "$demo/.install.lock" true; then
    echo 'demo install did not hold its namespace lock' >&2
    exit 1
fi
if ! flock -n "$wrq/.install.lock" true; then
    echo 'demo install blocked unrelated wrq namespace lock' >&2
    exit 1
fi
lock_timeout_status=0
WRQ_TOOLS_LOCK_TIMEOUT_SECS=1 run demo wrq-tools-install >"$work/lock-timeout.log" 2>&1 || lock_timeout_status=$?
if [[ $lock_timeout_status != 75 ]] || ! grep -Fq 'timed out after 1s waiting for install lock (demo)' "$work/lock-timeout.log"; then
    echo "expected lock timeout exit 75, got $lock_timeout_status" >&2
    cat "$work/lock-timeout.log" >&2
    exit 1
fi
printf 'probe\n' >&8
expect_ready wrq
printf 'overlap fixture: wrq clippy passed through mise during the locked demo install\n'
printf 'proceed\n' >&6
wait "$installer"
demo_bytes=$(size "$demo")
reader demo fmt rustfmt clippy <&9 &
pids+=("$!")
expect_ready demo
run wrq wrq-tools-install
run demo wrq-tools-install
finish_readers
for pid in "${pids[@]}"; do wait "$pid"; done
pids=()
test "$(<"$wrq/sentinel")" = untouched
printf 'overlap fixture: wrq clippy and demo rustfmt stayed usable\n'
for project in wrq demo; do
    dir="$TEST_VOLUME/projects/$project"
    test "$(readlink "$dir/mise/data/installs/rust/1.99.1/bin")" = "$dir/cargo/bin"
    test "$(wc -l < "$work/$project/installs")" = 1
    test -f "$dir/.wrq-complete/rust-cargo-1.99.1"
done
printf 'cold fixture: wrq %s bytes, demo %s bytes (cap: %s bytes)\n' "$wrq_bytes" "$demo_bytes" "$WRQ_TOOLS_MAX_BYTES"
test -f "$wrq/.wrq-complete/rust-clippy-1.99.1"
test ! -e "$demo/.wrq-complete/rust-clippy-1.99.1"
test -f "$demo/.wrq-complete/rust-rustfmt-1.99.1"
test ! -e "$wrq/.wrq-complete/rust-rustfmt-1.99.1"
ln -s "$demo/cargo/bin" "$wrq/mise/data/installs/rust/foreign"
# r[verify jobs.tools-paths]
refuses run wrq wrq-tools-install
rm "$wrq/mise/data/installs/rust/foreign"
test -d "$wrq/mise/data/installs/rust/.staged-99999999-incomplete"
test "$("$TEST_VOLUME/mise/data/installs/rust/1.99.1/cargo")" = legacy
# A cold namespace cannot install when the other namespaces and legacy files fill the volume.
mkdir "$work/capped"
cp "$work/wrq/mise.lock" "$work/capped/"
head -c 65536 /dev/zero > "$TEST_VOLUME/legacy-fill"
status=0
WRQ_TOOLS_MAX_BYTES=65536 run capped wrq-tools-install > "$work/cap.log" 2>&1 || status=$?
test "$status" = 75
# r[verify jobs.tools-cap]
grep -F 'above cap' "$work/cap.log"
test ! -e "$work/capped/installs"
# A stalled mise install is terminated after WRQ_TOOLS_INSTALL_TIMEOUT_SECS and releases the lock.
if command -v timeout >/dev/null 2>&1; then
    mkdir "$work/stalled"
    cp "$work/wrq/mise.lock" "$work/stalled/"
    stall_status=0
    WRQ_TOOLS_INSTALL_TIMEOUT_SECS=1 TEST_PAUSE_COMPONENT_INSTALL=1 run stalled wrq-tools-install > "$work/stalled.log" 2>&1 || stall_status=$?
    test "$stall_status" = 70
    grep -F 'exit 124' "$work/stalled.log" >/dev/null
    flock -n "$TEST_VOLUME/projects/stalled/.install.lock" true
fi
