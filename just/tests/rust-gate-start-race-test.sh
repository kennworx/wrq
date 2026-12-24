#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
repo=$PWD
mode=${1:-probe}
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/rust-gate-start-XXXXXX")
first= second=
cleanup() {
    [[ -z $first ]] || kill "$first" 2>/dev/null || :
    [[ -z $second ]] || kill "$second" 2>/dev/null || :
    rm -rf "$work"
}
trap cleanup EXIT
mkdir -p "$work/bin" "$work/project"
ln -s "$repo/just" "$work/project/just"
source just/tests/tools-fixture-env.sh
cp "$work/wrq-tools-env" docker/job-image/wrq-tools-{exec,install} "$work/bin/"
mkdir -p "$work/project/docker/job-image"
cp "$work/wrq-tools-env" docker/job-image/wrq-tools-install "$work/project/docker/job-image/"
mv "$work/bin/wrq-tools-install" "$work/bin/installer"
cp just/tests/rust-tools-fake-mise.sh "$work/bin/fake-mise"
export TEST_PROJECT="$work/project" TEST_ROOT="$TEST_VOLUME/projects/wrq"
export REAL_FLOCK=$(command -v flock) RACE_MODE="$mode"
export WRQ_TOOLS_PROJECT=wrq PATH="$work/bin:$PATH" WRQ_TOOLS_RETRY_DELAY_SCALE=0 WRQ_TOOLS_MAX_BYTES=42949672960
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
cat > "$work/bin/wrq-tools-install" <<'INSTALL'
#!/usr/bin/env bash
set -eu
installer "$@"
if [[ ${FIRST_GATE:-0} == 1 && $# == 0 ]]; then
    touch "$TEST_PROJECT/first-installed"
    read -r -t 4 _ <&7
elif [[ ${NEXT_GATE:-0} == 1 && $# == 0 ]]; then
    touch "$TEST_PROJECT/next-installed"
    read -r -t 4 _ <&5
fi
INSTALL
cat > "$work/bin/mise" <<'MISE'
#!/usr/bin/env bash
set -eu
if [[ ${1:-} == exec && ${2:-} == -- ]] && [[ ${3:-} == bash || ${3:-} == sh ]]; then
    if [[ ${3:-} == sh ]]; then
        [[ $MISE_AUTO_INSTALL == false && $MISE_NOT_FOUND_AUTO_INSTALL == false ]] || exit 99
        export ACTIVATED_FIXTURE=$'path\nwith newline'
        echo 'activation note (not part of environment)'
    fi
    entry="$TEST_ROOT/mise/data/installs/rust/1.99.1"
    if [[ $RACE_MODE == handoff ]]; then
        test -x "$entry/bin/cargo" || { echo 'activation saw a missing Rust entry' >&2; exit 70; }
        if [[ ${FIRST_GATE:-0} == 1 ]]; then
            rm -rf "$entry"
            touch "$TEST_PROJECT/entry-removed"
            read -r -t 4 _ <&8
        fi
    else
        rm -rf "$entry"
        touch "$TEST_PROJECT/entry-removed"
    fi
    shift 2
    exec "$@"
fi
exec fake-mise "$@"
MISE
cat > "$work/bin/flock" <<'FLOCK'
#!/usr/bin/env bash
set -eu
"$REAL_FLOCK" "$@"
# On the old path give the next activation the lock before heal-only runs.
if [[ $RACE_MODE == handoff && ${FIRST_GATE:-0} == 1 && $* == '-u 9' ]]; then
    read -r -t 4 _ <&6
fi
FLOCK
cat > "$work/bin/just" <<'JUST'
#!/usr/bin/env bash
set -eu
# The recipe itself must not keep the install lock.
[[ ${ACTIVATED_FIXTURE:-} == $'path\nwith newline' ]]
if [[ $RACE_MODE == probe ]]; then flock -n "$TEST_VOLUME/projects/${WRQ_TOOLS_PROJECT-default}/.install.lock" true; fi
test -x "$TEST_ROOT/mise/data/installs/rust/1.99.1/bin/cargo"
JUST
chmod +x "$work/bin/"*
cd "$TEST_PROJECT"
printf '[[tools.rust]]\nversion = "1.99.1"\n' > mise.lock
installer > "$work/cold.log" 2>&1 || { status=$?; tail -n 30 "$work/cold.log" >&2; exit "$status"; }
rustc="$TEST_ROOT/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu/bin/rustc"
mv "$rustc" "$rustc.real"
cat > "$rustc" <<'RUSTC'
#!/usr/bin/env bash
set -eu
if [[ ${SECOND_INSTALLER:-0} == 1 && ! -f $TEST_PROJECT/probing ]]; then
    touch "$TEST_PROJECT/probing"
    read -r -t 4 _ <&8
fi
exec "$0.real" "$@"
RUSTC
chmod +x "$rustc"
mkfifo "$work/first-go" "$work/second-go" "$work/unlock-go"
exec 7<>"$work/first-go" 8<>"$work/second-go" 6<>"$work/unlock-go"
await() {
    for ((i=0; i<100; i++)); do
        "$@" && return 0
        sleep 0.02
    done
    printf 'timed out waiting for %s\n' "$*" >&2
    tail -n 30 "$work/first.log" "$work/second.log" >&2 || :
    return 1
}
activation_attempted() {
    [[ -f entry-removed ]] || grep -Fq 'waiting for install lock before mise exec' "$work/first.log"
}
if [[ $mode == handoff ]]; then
    # Use a different fd for the second gate's post-install barrier.
    mkfifo "$work/next-go"
    exec 5<>"$work/next-go"
    FIRST_GATE=1 bash "$repo/just/scripts/clippy-entry.sh" gate > "$work/first.log" 2>&1 & first=$!
    NEXT_GATE=1 bash "$repo/just/scripts/clippy-entry.sh" gate > "$work/second.log" 2>&1 & second=$!
    await test -f first-installed
    await test -f next-installed
    printf 'go\n' >&7
    await test -f entry-removed
    printf 'go\n' >&5
    await grep -Fq 'waiting for install lock before mise exec' "$work/second.log"
    printf 'go\n' >&8
    status=0
    wait "$second" || status=$?
    second=
    printf 'go\n' >&6
    wait "$first" || { tail -n 30 "$work/first.log" >&2; exit 1; }; first=
    if (( status != 0 )); then tail -n 30 "$work/second.log" >&2; exit "$status"; fi
    echo 'two gates see restored Rust entries at lock handoff'
    exit 0
fi
FIRST_GATE=1 bash "$repo/just/scripts/clippy-entry.sh" gate > "$work/first.log" 2>&1 & first=$!
await test -f first-installed
SECOND_INSTALLER=1 installer > "$work/second.log" 2>&1 & second=$!
await test -f probing
printf 'go\n' >&7
await activation_attempted
printf 'go\n' >&8
status=0
wait "$second" || status=$?
second=
if (( status != 0 )); then
    printf 'second installer exited %s\n' "$status" >&2
    tail -n 30 "$work/second.log" >&2
    exit "$status"
fi
wait "$first" || { status=$?; tail -n 30 "$work/first.log" >&2; exit "$status"; }; first=
if grep -Fq 'installing locked tools' "$work/second.log"; then
    echo 'second installer reinstalled warm tools' >&2; exit 1
fi
echo 'overlapping gate activation and Rust verification passed'
