#!/bin/sh
# Run against the mise supplied by the generic job image (or set MISE locally).
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
work="$root/tmp/mise-lock-check-$$"
trap 'rm -rf "$work"' EXIT HUP INT TERM
mkdir -p "$work"
printf '%s\n' '[tools]' '"github:casey/just" = { version = "1.59.0", asset_pattern = "just-*-x86_64-unknown-linux-musl.tar.gz" }' > "$work/mise.toml"
printf '%s\n' '[[tools."github:casey/just"]]' 'version = "1.59.0"' 'backend = "github:casey/just"' '[tools."github:casey/just".options]' 'asset_pattern = "just-*-x86_64-unknown-linux-musl.tar.gz"' '[tools."github:casey/just"."platforms.linux-x64"]' 'checksum = "sha256:409044617b6f06517c1035e55ca38c8c856ff8b650e41bc2aa1ef82d5903a23e"' 'url = "https://github.com/casey/just/releases/download/1.59.0/just-1.59.0-x86_64-unknown-linux-musl.tar.gz"' > "$work/mise.lock"
cd "$work"
export MISE_TRUSTED_CONFIG_PATHS="$root"
export MISE_CEILING_PATHS="$root"
"${MISE:-mise}" lock --check
printf '%s\n' '[tools]' '"github:casey/just" = { version = "1.58.0", asset_pattern = "just-*-x86_64-unknown-linux-musl.tar.gz" }' > mise.toml
if "${MISE:-mise}" lock --check; then
  echo 'inconsistent lock was accepted' >&2
  exit 1
fi
printf '%s\n' '[tools]' 'rust = { version = "1.99.1", profile = "minimal", components = "clippy,rustfmt,llvm-tools-preview" }' > mise.toml
printf '%s\n' '[[tools.rust]]' 'version = "1.99.1"' 'backend = "core:rust"' > mise.lock
if "${MISE:-mise}" lock --check; then
  echo 'rust lock without options was accepted' >&2
  exit 1
fi
echo 'mise lock check: consistent accepted, inconsistent rejected'
