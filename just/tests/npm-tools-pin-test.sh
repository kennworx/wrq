#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
for item in 'node node' '@typespec/compiler typespec' '@typespec/http typespec-http' '@martynovs/typespec-rust-api typespec-rust-api'; do
    read -r package pin <<<"$item"
    version=$(<"just/deps/$pin.version")
    if [[ $package == node ]]; then key=node; else key="npm:$package"; fi
    grep -F "$key" mise.toml | grep -F "\"$version\"" >/dev/null
    if [[ $key == node ]]; then heading='[[tools.node]]'; else heading="[[tools.\"$key\"]]"; fi
    grep -A1 -Fx "$heading" mise.lock | grep -Fx "version = \"$version\"" >/dev/null
done
openspec=$(awk -F '"' '/^"npm:@fission-ai\/openspec"/ {print $4}' mise.toml)
[[ "$openspec" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
grep -A1 -Fx '[[tools."npm:@fission-ai/openspec"]]' mise.lock | grep -Fx "version = \"$openspec\"" >/dev/null
printf 'Node and npm package pins match the tools lock\n'
