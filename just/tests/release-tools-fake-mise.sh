#!/usr/bin/env bash
set -euo pipefail
source "$TEST_MISE_PREFLIGHT"
case "$*" in
  'env --json-extended') printf '{}\n' ;;
  'install --locked --dry-run-code') test -f "$TEST_PROJECT/installed" ;;
  'exec -- '*)
    shift 2
    export PATH="$TEST_PROJECT/toolchain:$PATH"
    exec "$@" ;;
  'ls --json')
    jq -n --arg root "$TEST_ROOT" '{"github:nextest-rs/nextest":[{"version":"1","active":true,"install_path":($root+"/mise/data/installs/github-nextest-rs-nextest/1")}],"github:taiki-e/cargo-llvm-cov":[{"version":"1","active":true,"install_path":($root+"/mise/data/installs/github-taiki-e-cargo-llvm-cov/1")}],"github:minikin/cargo-crap":[{"version":"1","active":true,"install_path":($root+"/mise/data/installs/github-minikin-cargo-crap/1")}],"github:mozilla/sccache":[{"version":"1","active":true,"install_path":($root+"/mise/data/installs/github-mozilla-sccache/1")}],"github:casey/just":[{"version":"1","active":true,"install_path":($root+"/mise/data/installs/github-casey-just/1")}]}';;
  'install --locked'|'install --locked github:casey/just@1'|'install --locked github:taiki-e/cargo-llvm-cov@1'|'install github:'*)
    if [[ $2 != --locked ]]; then set -- install --locked "$2"; fi
    flock -n "$TEST_VOLUME/projects/${WRQ_TOOLS_PROJECT-default}/.install.lock" true && { echo 'install lock missing' >&2; exit 1; }
    printf '%s\n' "${3:-all}" >> "$TEST_PROJECT/installs"
    if [[ ${3:-} == '' && -f $TEST_PROJECT/installed ]]; then exit 0; fi
    if [[ ${3:-} != '' && -f $TEST_PROJECT/fail ]]; then exit 1; fi
    for pair in github-nextest-rs-nextest:cargo-nextest github-taiki-e-cargo-llvm-cov:cargo-llvm-cov github-minikin-cargo-crap:cargo-crap github-mozilla-sccache:sccache github-casey-just:just; do
      slug=${3#github:}; slug=github-${slug%/*}-${slug#*/}; slug=${slug%@*}
      [[ ${3:-all} == all || $slug == "${pair%:*}" ]] || continue
      dir="$TEST_ROOT/mise/data/installs/${pair%:*}/1/bin"
      mkdir -p "$dir"; printf '#!/bin/sh\n' > "$dir/${pair#*:}"; chmod +x "$dir/${pair#*:}"
    done
    mkdir -p "$TEST_PROJECT/toolchain"
    printf '#!/bin/sh\nexit 0\n' > "$TEST_PROJECT/toolchain/fixture-cargo"
    chmod +x "$TEST_PROJECT/toolchain/fixture-cargo"
    if [[ ${3:-all} == all || ${3:-} == github:taiki-e/cargo-llvm-cov@1 ]]; then
    printf '%s\n' '#!/bin/sh' 'command -v fixture-cargo >/dev/null || { echo "toolchain unavailable" >&2; exit 1; }' 'test ! -f "$TEST_PROJECT/broken-llvm" || { seq 1 25 | while read -r n; do echo "llvm diagnostic $n" >&2; done; exit 42; }' '[ "$*" = "llvm-cov --version" ] || { echo "llvm-cov subcommand missing" >&2; exit 1; }' 'test ! -f "$TEST_PROJECT/empty-llvm" || { seq 1 25 | while read -r n; do echo "empty diagnostic $n" >&2; done; exit 0; }' 'echo "cargo-llvm-cov 1"' > "$TEST_ROOT/mise/data/installs/github-taiki-e-cargo-llvm-cov/1/bin/cargo-llvm-cov"
    fi
    touch "$TEST_PROJECT/installed" ;;
  *) echo "unexpected mise call: $*" >&2; exit 1 ;;
esac
