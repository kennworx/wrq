#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/runner-version-entry-XXXXXX")
trap 'rm -rf "$work"' EXIT
source just/tests/generic-entry-fixture.sh
prepare_generic_entry
cp just/scripts/runner-version-build.sh "$work/bin/"
export EXEC_FAKE_MISE=1 ENTRY_ROOT="$root" CARGO_TARGET_DIR="$work/target"

# Supply the image's manifest helper from the checkout without rewriting the entry.
cat > "$work/bash-env" <<'ENV'
unset BASH_ENV
source() {
    if [[ $1 == /usr/local/share/wrq-build/runner-version-manifest.sh ]]; then
        builtin source "$ENTRY_ROOT/just/scripts/runner-version-manifest.sh"
    else
        builtin source "$@"
    fi
}
ENV
cat > "$work/bin/cargo" <<'CARGO'
#!/usr/bin/env bash
set -eu
source "$ENTRY_ASSERT_ENV"
[[ ${MISE_ACTIVATED:-} == 1 && $PWD == */checkout && $* == 'build --locked --release -p wrq-cli' ]]
echo cargo >> "$ENTRY_CALLS"
mkdir -p "$CARGO_TARGET_DIR/release"
cat > "$CARGO_TARGET_DIR/release/wrq" <<'WRQ'
#!/usr/bin/env bash
case $* in
    version) echo 'wrq 1.2.3' ;;
    'version --check') echo '{"protocol":5,"ledger_schema":7}' ;;
    *) exit 99 ;;
esac
WRQ
chmod +x "$CARGO_TARGET_DIR/release/wrq"
CARGO
cat > "$work/bin/npx" <<'NPX'
#!/usr/bin/env bash
set -eu
source "$ENTRY_ASSERT_ENV"
[[ ${MISE_ACTIVATED:-} == 1 && $PWD == */checkout/ui ]]
case $* in
    '--yes pnpm@9.15.9 install --frozen-lockfile') echo ui-install >> "$ENTRY_CALLS" ;;
    '--yes pnpm@9.15.9 build') echo ui-build >> "$ENTRY_CALLS"; mkdir dist; touch dist/index.html ;;
    *) exit 99 ;;
esac
NPX
chmod +x "$work/bin/"{cargo,npx}
mkdir -p "$work/source/ui"
tar -cf "$work/wrq-source.tar" -C "$work/source" ui
commit=0123456789abcdef0123456789abcdef01234567
version=1.2.3-${commit:0:7}-20261216T000001Z
run_entry() (
    mkdir "$work/$1"
    cp "$work/wrq-source.tar" "$work/$1/"
    cd "$work/$1"
    : > "$ENTRY_CALLS"
    BASH_ENV="$work/bash-env" bash "$work/bin/runner-version-build.sh" \
        https://example.invalid/wrq.git main "$commit" "$version"
)

run_entry success
[[ $(<"$ENTRY_CALLS") == $'check\ninstall\nactivate <bash> <-e>\ncargo\nui-install\nui-build' ]]
[[ -f $work/success/candidate/ui/index.html ]]
grep -Fx "version = \"$version\"" "$work/success/candidate/manifest.toml"

status=0
INSTALL_STATUS=23 run_entry failed-install || status=$?
[[ $status == 23 && $(<"$ENTRY_CALLS") == $'check\ninstall' && ! -e $work/failed-install/candidate ]]
status=0
ACTIVATE_STATUS=24 run_entry failed-activation || status=$?
[[ $status == 24 && $(<"$ENTRY_CALLS") == $'check\ninstall\nactivate <bash> <-e>' && ! -e $work/failed-activation/candidate ]]
echo 'runner-version entry: namespace, build order, and install and activation failures checked'
