#!/usr/bin/env bash
set -euo pipefail
source "$TEST_MISE_PREFLIGHT"
case "$*" in
  'env --json-extended') printf '{}\n' ;;
  'exec -- '*) shift 2; "$@" ;;
  'config get tools.rust.components') exit 1 ;;
  'install --locked --dry-run-code') test -f "$TEST_PROJECT/installed" ;;
  'ls --json') jq -n --arg r "$TEST_ROOT/mise/data/installs" '{node:[{"version":"22.23.5","active":true,"install_path":($r+"/node/22.23.5")}],"npm:@fission-ai/openspec":[{"version":"1.3.1","active":true,"install_path":($r+"/npm-fission-ai-openspec/1.3.1")}],"npm:@typespec/compiler":[{"version":"1.18.0","active":true,"install_path":($r+"/npm-typespec-compiler/1.18.0")}],"npm:@typespec/http":[{"version":"1.18.0","active":true,"install_path":($r+"/npm-typespec-http/1.18.0")}],"npm:@martynovs/typespec-rust-api":[{"version":"0.2.0","active":true,"install_path":($r+"/npm-martynovs-typespec-rust-api/0.2.0")}]}';;
  'install --locked'|'install --locked '*|'install '*)
    if [[ $2 != --locked ]]; then set -- install --locked "$2"; fi
    flock -n "$TEST_VOLUME/projects/${WRQ_TOOLS_PROJECT-default}/.install.lock" true && { echo 'install lock missing' >&2; exit 1; }
    printf '%s\n' "${3:-all}" >> "$TEST_PROJECT/installs"
    if [[ ${3:-} == '' && -f $TEST_PROJECT/installed ]]; then exit 0; fi
    [[ ! -f $TEST_PROJECT/fail ]] || exit 1
    root="$TEST_ROOT/mise/data/installs"
    if [[ ${3:-all} == all || ${3:-} == node@22.23.5 ]]; then
      mkdir -p "$root/node/22.23.5/bin"
      for tool in node npm npx; do
        if [[ $tool == node ]]; then output=v22.23.5; else output=10.9.4; fi
        printf '#!/bin/sh\necho %s\n' "$output" > "$root/node/22.23.5/bin/$tool"; chmod +x "$root/node/22.23.5/bin/$tool"
      done
    fi
    for spec in 'npm-fission-ai-openspec:1.3.1:@fission-ai/openspec' 'npm-typespec-compiler:1.18.0:@typespec/compiler' 'npm-typespec-http:1.18.0:@typespec/http' 'npm-martynovs-typespec-rust-api:0.2.0:@martynovs/typespec-rust-api'; do
      IFS=: read -r dir version name <<<"$spec"
      [[ ${3:-all} == all || ${3:-} == "npm:$name@$version" ]] || continue
      mkdir -p "$root/$dir/$version/lib/node_modules/$name"
      jq -n --arg name "$name" --arg version "$version" '{name:$name,version:$version}' > "$root/$dir/$version/lib/node_modules/$name/package.json"
    done
    for pair in 'npm-fission-ai-openspec:1.3.1:openspec' 'npm-typespec-compiler:1.18.0:tsp'; do
      IFS=: read -r dir version binary <<<"$pair"
      if [[ $binary == openspec ]]; then name=@fission-ai/openspec; else name=@typespec/compiler; fi
      [[ ${3:-all} == all || ${3:-} == "npm:$name@$version" ]] || continue
      mkdir -p "$root/$dir/$version/bin"
      printf '#!/bin/sh\nexit 0\n' > "$root/$dir/$version/bin/$binary"
      chmod +x "$root/$dir/$version/bin/$binary"
    done
    touch "$TEST_PROJECT/installed" ;;
  *) echo "unexpected mise call: $*" >&2; exit 1 ;;
esac
