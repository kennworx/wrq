# Prepare the image wrapper and fake tools for an actual CI entry.
prepare_generic_entry() {
    mkdir -p "$work/bin"
    source just/tests/tools-fixture-env.sh
    cp "$work/wrq-tools-env" docker/job-image/wrq-tools-exec "$work/bin/"
    mkdir -p "$TEST_VOLUME"
    export ENTRY_CALLS="$work/calls" PATH="$work/bin:$PATH"
    unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME MISE_CARGO_HOME MISE_RUSTUP_HOME WRQ_TOOLS_COMPLETE_DIR
    unset PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR INSTALL_STATUS ACTIVATE_STATUS EXEC_FAKE_MISE MISE_ACTIVATED
    export ENTRY_ASSERT_ENV="$work/assert-env"
    cat > "$ENTRY_ASSERT_ENV" <<'ENV'
ns="$TEST_VOLUME/projects/wrq"
: "${WRQ_TOOLS_PROJECT:?missing tools namespace}"
[[ $WRQ_TOOLS_PROJECT == wrq && ${MISE_DATA_DIR:-} == "$ns/mise/data" &&
    ${MISE_CACHE_DIR:-} == "$ns/mise/cache" && ${MISE_STATE_DIR:-} == "$ns/mise/state" &&
    ${RUSTUP_HOME:-} == "$ns/rustup" && ${CARGO_HOME:-} == "$ns/cargo" &&
    ${WRQ_TOOLS_COMPLETE_DIR:-} == "$ns/.wrq-complete" && $PATH == "$ns/cargo/bin:"* ]] || {
    echo 'entry did not select the wrq tools paths' >&2
    exit 1
}
ENV
    cat > "$work/bin/wrq-tools-install" <<'INSTALL'
#!/usr/bin/env bash
set -eu
source "$ENTRY_ASSERT_ENV"
case $#:$* in
    1:--check-env) echo check >> "$ENTRY_CALLS" ;;
    0:) echo install >> "$ENTRY_CALLS"; exit "${INSTALL_STATUS:-0}" ;;
    *)
        [[ $1 == --exec ]] || exit 99
        shift
        printf 'activate' >> "$ENTRY_CALLS"
        printf ' <%s>' "$@" >> "$ENTRY_CALLS"
        printf '\n' >> "$ENTRY_CALLS"
        (( ${ACTIVATE_STATUS:-0} == 0 )) || exit "$ACTIVATE_STATUS"
        if [[ ${EXEC_FAKE_MISE:-} == 1 ]]; then
            export MISE_ACTIVATED=1
            exec "$@"
        fi ;;
esac
INSTALL
    chmod +x "$work/bin/"*
}

check_generic_entry() (
    prepare_generic_entry
    entry="$PWD/just/scripts/clippy-entry.sh"
    mkdir -p "$work/project/docker/job-image"
    cp "$work/bin/wrq-tools-install" "$work/project/docker/job-image/"
    cd "$work/project"
    expected=$(printf ' <%s>' "$@")
    : > "$ENTRY_CALLS"
    bash "$entry" "$@"
    [[ $(<"$ENTRY_CALLS") == $'check\ninstall\nactivate <bash> <just/scripts/ci-entry.sh>'"$expected" ]]
    : > "$ENTRY_CALLS"
    status=0
    INSTALL_STATUS=23 bash "$entry" "$@" || status=$?
    [[ $status == 23 && $(<"$ENTRY_CALLS") == $'check\ninstall' ]]
)
