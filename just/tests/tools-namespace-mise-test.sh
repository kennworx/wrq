#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/tools-mise-XXXXXX")
trap 'rm -rf "$work"' EXIT
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-{exec,install} "$work/"
mkdir -p "$work/home" "$work/project"
export HOME="$work/home" XDG_CONFIG_HOME="$work/home/config" WRQ_TOOLS_PROJECT=wrq
unset MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME WRQ_TOOLS_COMPLETE_DIR
unset MISE_CARGO_HOME MISE_RUSTUP_HOME PLAYWRIGHT_BROWSERS_PATH QUINT_HOME PUPPETEER_CACHE_DIR npm_config_cache BUN_INSTALL_CACHE_DIR
export MISE_TRUSTED_CONFIG_PATHS="$work/project" MISE_CEILING_PATHS="$work"
cd "$work/project"
refuses() {
    local key=$1 status=0
    shift
    "$@" > "$work/result" 2>&1 || status=$?
    if [[ $status != 64 ]] || ! grep -Fq "$key" "$work/result"; then
        printf 'expected %s refusal, got exit %s\n' "$key" "$status" >&2
        head -30 "$work/result" >&2
        return 1
    fi
}
for tool in "$work/wrq-tools-exec" "$work/wrq-tools-install"; do
    args=(); [[ $tool != *-exec ]] || args=(true)
    printf '[env]\nCARGO_HOME = false\n' > mise.toml
    refuses CARGO_HOME "$tool" "${args[@]}"
    printf '[env]\n_.path = ["%s/projects/ruex/cargo/bin"]\n' "$TEST_VOLUME" > mise.toml
    refuses PATH "$tool" "${args[@]}"
    for home in cargo rustup; do
        printf '[settings.rust]\n%s_home = "%s/%s"\n' "$home" "$TEST_VOLUME" "$home" > mise.toml
        refuses "$home" "$tool" "${args[@]}"
    done
    : > mise.toml
    refuses MISE_CARGO_HOME env MISE_CARGO_HOME="$TEST_VOLUME/cargo" "$tool" "${args[@]}"
    refuses MISE_RUSTUP_HOME env MISE_RUSTUP_HOME="$TEST_VOLUME/rustup" "$tool" "${args[@]}"
done
printf '[env]\n_.path = ["%s/projects/wrq/cargo/bin"]\n' "$TEST_VOLUME" > mise.toml
"$work/wrq-tools-exec" mise exec -- /usr/bin/printenv CARGO_HOME | grep -Fx "$TEST_VOLUME/projects/wrq/cargo"
test ! -e "$TEST_VOLUME/cargo" && test ! -e "$TEST_VOLUME/rustup"
printf 'pinned mise rejected environment removals, foreign PATH and redirected backend homes\n'

cat > mise.toml <<'TOML'
[settings]
experimental = true

[deps.sentinel]
auto = true
sources = ["provider-input"]
outputs = ["provider-ran"]
run = "touch provider-ran"
TOML
touch provider-input
"$work/wrq-tools-exec" true
if [[ -e provider-ran ]]; then
    echo 'preflight ran a stale automatic dependency provider' >&2
    exit 1
fi
printf '\n[env]\nCARGO_HOME = false\n' >> mise.toml
refuses CARGO_HOME "$work/wrq-tools-install"
test ! -e provider-ran
# A normal mise exec runs the provider, proving the fixture was stale and enabled.
mise exec -- true
test -f provider-ran
printf 'pinned mise preflight skipped the stale automatic dependency provider\n'
