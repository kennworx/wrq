#!/usr/bin/env bash
# mise npm installs use either the npm or aube layout.
project_npm_package_dir() {
    local prefix=$1 package=$2
    local npm="$prefix/lib/node_modules/$package" aube="$prefix/node_modules/$package"
    if [ -f "$npm/package.json" ]; then
        printf '%s\n' "$npm"
    elif [ -f "$aube/package.json" ]; then
        printf '%s\n' "$aube"
    else
        printf 'error: missing %s (looked for %s and %s)\n' "$package" "$npm/package.json" "$aube/package.json" >&2
        return 1
    fi
}

# Populate a private node_modules directory from the three selected mise prefixes.
project_typespec_modules() {
    local modules=$1 entries package prefix target
    entries=$(mise ls --json)
    for package in @typespec/compiler @typespec/http @martynovs/typespec-rust-api; do
        prefix=$(jq -er --arg name "npm:$package" '.[$name] | map(select(.active == true)) | if length == 1 then .[0].install_path else error("expected one active install for " + $name) end' <<< "$entries")
        target=$(project_npm_package_dir "$prefix" "$package") || return 1
        mkdir -p "$modules/${package%/*}"
        ln -s "$target" "$modules/$package"
    done
}
