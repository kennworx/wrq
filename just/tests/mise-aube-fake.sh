#!/usr/bin/env bash
set -euo pipefail
source "$TEST_MISE_PREFLIGHT"
p="$TEST_ROOT/mise/data/installs/npm-typespec-http/1.18.0~aube~$(<"$TEST_PROJECT/graph")"
case "$*" in
  'env --json-extended') printf '{}\n' ;;
  'ls --json') jq -n --arg p "$p" '{"npm:@typespec/http":[{"version":"1.18.0","active":true,"install_path":$p}]}' ;;
  'install --locked --dry-run-code') test -f "$p/installed" ;;
  'install --locked'|'install --locked npm:@typespec/http@1.18.0'|'install npm:@typespec/http@1.18.0')
    printf '%s\n' "$*" >> "$TEST_PROJECT/calls"
    [[ ! -e $TEST_PROJECT/fail && ! -e $p/partial ]] || exit 1
    if [[ $* == 'install --locked' && -f $p/installed ]]; then exit 0; fi
    mkdir -p "$p/node_modules/@typespec/http"
    printf '{"name":"@typespec/http","version":"1.18.0"}' > "$p/node_modules/@typespec/http/package.json"
    touch "$p/installed" ;;
  *) echo "unexpected mise call: $*" >&2; exit 1 ;;
esac
