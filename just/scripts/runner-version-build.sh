#!/usr/bin/env bash
set -euo pipefail
source /usr/local/share/wrq-build/runner-version-manifest.sh

repo=$1 branch=$2 commit=$3 version=$4
[[ "$commit" =~ ^[0-9a-f]{40}$ ]]
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+-${commit:0:7}-[0-9]{8}T[0-9]{6}Z$ ]]
git check-ref-format "refs/heads/$branch"
[[ "$repo" == https://* ]]
mkdir checkout
tar -xf wrq-source.tar -C checkout

cd checkout
installer=$(dirname "$(realpath -- "$0")")/wrq-tools-install
WRQ_TOOLS_PROJECT=wrq wrq-tools-exec bash -ec '
    wrq-tools-install
    exec bash "$1" --exec bash -e
' bash "$installer" <<'BUILD'
cargo build --locked --release -p wrq-cli
cd ui
npx --yes pnpm@9.15.9 install --frozen-lockfile
npx --yes pnpm@9.15.9 build
BUILD

mkdir ../candidate
cp "$CARGO_TARGET_DIR/release/wrq" ../candidate/wrq
cp -r ui/dist ../candidate/ui
crate_version=$(../candidate/wrq version | awk '{print $2}')
[[ "$version" == "$crate_version"-* ]]
write_manifest ../candidate/wrq "$version" > ../candidate/manifest.toml
printf 'runner version: %s\n' "$version"
