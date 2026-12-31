#!/usr/bin/env bash
# Real Linux/amd64 toolchains; downloads for the two locks take about 75s on a fast link.
set -euo pipefail
cd "$(dirname "$0")/../.."
installer="$PWD/docker/job-image/wrq-tools-install"
candidate_lock=${1:?pass the mise.lock from the candidate gate checkout}
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/e2e-rust-components-XXXXXX")
trap 'rm -rf "$work"' EXIT
root="$work/tools"
rustup=$(command -v rustup)
export CARGO_HOME="$root/cargo" RUSTUP_HOME="$root/rustup" RUSTUP_AUTO_INSTALL=0
export WRQ_TOOLS_COMPLETE_DIR="$root/.wrq-complete"
unset RUSTUP_TOOLCHAIN
mkdir -p "$WRQ_TOOLS_COMPLETE_DIR" "$CARGO_HOME" "$work/project/.cargo"
cp mise.lock "$work/wrq.lock"
cp "$candidate_lock" "$work/candidate.lock"

# Load the installer's lock parser and probe, not the entry that takes the shared lock.
source <(awk '/^locked_rust\(\)/ { parse=1 } /^warn_postinstalls\(\)/ { parse=0 } /^rust_host=/ { probe=1 } /^verify_effective_rust\(\)/ { exit } parse || probe' "$installer")
declare -A rust_components=() rust_locked_targets=() seen=()
miri_version=''
cd "$work/project"
printf '[alias]\nmiri = "does-not-exist"\n' > .cargo/config.toml
for project in wrq candidate; do
    cp "$work/$project.lock" mise.lock
    rows=$(locked_rust)
    [[ -n $rows ]] || { echo "$project mise.lock lists no Rust toolchains" >&2; exit 1; }
    while read -r version components targets; do
        args=()
        if [[ $components != - ]]; then args+=(--component "$components"); fi
        if [[ $targets != - ]]; then args+=(--target "$targets"); fi
        timeout 240 "$rustup" toolchain install "$version-$rust_host" --profile minimal --no-self-update "${args[@]}"
        rust_components[$version]=$components
        rust_locked_targets[$version]=$targets
        verify_rust_components "$version"
        seen[$version]=1
        if [[ ,$components, == *,miri,* ]]; then miri_version=$version; fi
        printf '%s: verified Rust %s (%s; targets: %s)\n' "$project" "$version" "$components" "$targets"
    done <<< "$rows"
done
[[ -n $miri_version ]] || { echo 'neither lock lists Miri; cannot run the nightly regression' >&2; exit 1; }
# Check environment aliases too, separately from the project config.
rm .cargo/config.toml
CARGO_ALIAS_MIRI=does-not-exist verify_rust_components "$miri_version"

# Run negative probes in subshells so a fatal shell error also reaches the refusal check.
# Keep the moved binary on the fallback PATH: it cannot satisfy a missing pinned component.
nightly_bin="$RUSTUP_HOME/toolchains/$miri_version-$rust_host/bin"
mkdir "$work/fallback"
for tool in cargo-miri miri; do
    mv "$nightly_bin/$tool" "$work/fallback/"
    if (PATH="$work/fallback:$PATH" verify_rust_components "$miri_version") 2> "$work/refusal"; then
        echo "nightly without $tool accepted" >&2
        exit 1
    fi
    if ! grep -F "$miri_version-$rust_host: miri missing or unusable" "$work/refusal"; then
        echo "missing expected refusal for nightly without $tool" >&2
        cat "$work/refusal" >&2
        exit 1
    fi
    mv "$work/fallback/$tool" "$nightly_bin/"
done

# Substitute one of the other real compilers with a different version signature.
compiler_version=$("$nightly_bin/rustc" --version)
for version in "${!seen[@]}"; do
    compiler="$RUSTUP_HOME/toolchains/$version-$rust_host/bin/rustc"
    [[ $("$compiler" --version) != "$compiler_version" ]] || continue
    mv "$nightly_bin/rustc" "$work/fallback/"
    ln -s "$compiler" "$nightly_bin/rustc"
    if (verify_rust_components "$miri_version") 2> "$work/refusal"; then
        echo 'nightly with a different compiler commit accepted' >&2
        exit 1
    fi
    if ! grep -F "$miri_version-$rust_host: miri could not verify a matching compiler commit" "$work/refusal"; then
        echo 'missing expected refusal for nightly with a different compiler commit' >&2
        cat "$work/refusal" >&2
        exit 1
    fi
    exit 0
done
echo 'the locks provide no second compiler for the Miri mismatch test' >&2
exit 1
