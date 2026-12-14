#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
for spec in 'nextest-rs/nextest cargo-nextest' 'taiki-e/cargo-llvm-cov cargo-llvm-cov' 'minikin/cargo-crap cargo-crap' 'mozilla/sccache sccache' 'casey/just just'; do
    read -r repo tool <<<"$spec"
    version=$(<"just/deps/$tool.version")
    grep -F "\"github:$repo\"" mise.toml | grep -F "version = \"$version\"" >/dev/null
    grep -A1 -Fx "[[tools.\"github:$repo\"]]" mise.lock | grep -Fx "version = \"$version\"" >/dev/null
    grep -A1 -Fx "[tools.\"github:$repo\".\"platforms.linux-x64\"]" mise.lock | grep -E '^checksum = "sha256:[0-9a-f]{64}"$' >/dev/null
done
printf 'prebuilt tool pins and lock present\n'
