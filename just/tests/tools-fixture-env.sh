# Sourced from the repository root after the test creates $work/bin.
# The gate itself may already be inside the wrq namespace; fixtures own their paths.
unset MISE_CARGO_HOME MISE_RUSTUP_HOME WRQ_TOOLS_COMPLETE_DIR
export WRQ_TOOLS_PROJECT=default TEST_VOLUME="$work/tools"
export TEST_MISE_PREFLIGHT="$PWD/just/tests/tools-fake-mise-preflight.sh"
awk -v root="$TEST_VOLUME" '$0 == "root=/opt/wrq/tools" { print "root=" root; next } { print }' \
    docker/job-image/wrq-tools-env > "$work/wrq-tools-env"
