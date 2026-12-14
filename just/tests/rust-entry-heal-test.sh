#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-entry-heal-XXXXXX")
trap 'rm -rf "$work"' EXIT
awk '/^rust_entry_version\(\) \{/,/^}/; /^probe_rust_entry_cargo\(\) \{/,/^}/; /^heal_rust_directory\(\) \{/,/^}/; /^heal_rust_entries\(\) \{/,/^}/' docker/job-image/wrq-tools-install > "$work/function"
source "$work/function"
parent="$work/rust"; manifest="$work/manifest"; target="$work/toolchain"
mkdir -p "$parent" "$target/bin" "$work/empty/bin" "$work/failing/bin"
printf '#!/bin/sh\nexit 0\n' > "$target/bin/cargo"
printf '#!/bin/sh\nexit 1\n' > "$work/failing/bin/cargo"
chmod +x "$target/bin/cargo" "$work/failing/bin/cargo"
printf 'alias\tmissing\t%s\nmissing\t%s\t%s\ndangling\t%s\t%s\ngone\t%s\t%s\nhealthy\t%s\t%s\nempty\t%s\t%s\nfailing\t%s\t%s\n' "$target" "$target" "$target" "$target" "$target" "$work/gone" "$work/gone" "$target" "$target" "$work/empty" "$work/empty" "$work/failing" "$work/failing" > "$manifest"
ln -s "$work/gone" "$parent/dangling"
ln -s "$work/gone" "$parent/gone"
mkdir "$parent/healthy" "$parent/present-dir"
printf 'dir-alias\tmissing-dir\t%s\ndir\tmissing-dir\t%s\ndir\tgone-dir\t%s\ndir\tpresent-dir\t%s\n' "$target" "$target/bin" "$work/gone" "$target/bin" >> "$manifest"
before=$(stat -c %i "$parent/healthy")
dir_before=$(stat -c %i "$parent/present-dir")
heal_rust_entries "$parent" "$manifest" > "$work/log" 2>&1
[[ $(readlink "$parent/missing") == "$target" && $(readlink "$parent/dangling") == "$target" && $(readlink "$parent/alias") == missing ]]
[[ $(readlink "$parent/gone") == "$work/gone" && $(stat -c %i "$parent/healthy") == "$before" ]]
grep -F 'healed Rust entry missing' "$work/log" >/dev/null
grep -F 'healed Rust entry dangling' "$work/log" >/dev/null
grep -F 'cannot heal Rust entry gone' "$work/log" >/dev/null
[[ ! -e $parent/empty && ! -L $parent/empty && ! -e $parent/failing && ! -L $parent/failing ]]
grep -F 'cannot heal Rust entry empty' "$work/log" >/dev/null
grep -F 'cannot heal Rust entry failing' "$work/log" >/dev/null
grep -F 'healed Rust directory entry missing-dir' "$work/log" >/dev/null
grep -F "cannot heal Rust directory entry gone-dir -> $work/gone: bin target missing or cargo failed" "$work/log" >/dev/null
[[ $(readlink "$parent/missing-dir/bin") == "$target/bin" && $(readlink "$parent/dir-alias") == missing-dir && -e $parent/dir-alias && ! -e $parent/gone-dir && $(stat -c %i "$parent/present-dir") == "$dir_before" ]]
if grep -F 'cannot heal Rust directory entry present-dir' "$work/log"; then exit 1; fi
rm "$manifest" "$parent/missing"
heal_rust_entries "$parent" "$manifest" > "$work/no-manifest" 2>&1
[[ ! -e $parent/missing && ! -s $work/no-manifest ]]
echo 'Rust manifest entry healing passed'
