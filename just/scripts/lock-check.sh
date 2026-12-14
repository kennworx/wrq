#!/usr/bin/env bash
# Fails when Cargo.lock does not already match the manifests: a build would rewrite it, and any `--locked` build fails.
set -euo pipefail
cargo metadata --locked --format-version 1 >/dev/null
