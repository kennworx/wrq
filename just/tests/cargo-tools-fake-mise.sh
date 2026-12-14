#!/usr/bin/env bash
set -euo pipefail
source "$TEST_MISE_PREFLIGHT"
base="$TEST_ROOT/mise/data/installs"
case "$*" in
  'env --json-extended') echo '{}' ;;
  'ls --json') echo '{}' ;;
  'install --locked --dry-run-code') [[ -d $base/sccache/2 && -d $base/cargo-example-tool/1 ]] ;;
  'install sccache@2') printf '%s\n' "$2" >> "$TEST_PROJECT/calls"; mkdir -p "$base/sccache/2" ;;
  'install cargo:example/tool@1')
    [[ -d $base/sccache/2 ]] || { echo 'sccache dependency missing' >&2; exit 1; }
    printf '%s\n' "$2" >> "$TEST_PROJECT/calls"; mkdir -p "$base/cargo-example-tool/1" ;;
  *) echo "unexpected mise call: $*" >&2; exit 1 ;;
esac
