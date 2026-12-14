#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
version=$(<just/deps/rust.version)
grep -Fx "channel = \"$version\"" rust-toolchain.toml >/dev/null
grep -Fx "rust = { version = \"$version\", profile = \"minimal\", components = \"clippy,rustfmt,llvm-tools-preview\" }" mise.toml >/dev/null
grep -A1 -Fx '[[tools.rust]]' mise.lock | grep -Fx "version = \"$version\"" >/dev/null
printf 'Rust toolchain pin and components agree\n'
