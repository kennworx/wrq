#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/../../scripts/project-tools.sh"
SECONDS=0
wrq-tools-install
echo "install-seconds=$SECONDS"
for tool in node npm npx openspec tsp; do mise exec -- "$tool" --version; done
for package in @typespec/http @martynovs/typespec-rust-api; do
    prefix=$(mise where "npm:$package")
    path=$(project_npm_package_dir "$prefix" "$package")
    jq -r '[.name,.version] | @tsv' "$path/package.json"
done
