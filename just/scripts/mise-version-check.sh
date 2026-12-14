#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
pin=$(<just/deps/mise.version)
version=$(mise --version)
version=${version%% *}
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ || ! $pin =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "error: unexpected mise version '$version' or pin '$pin'" >&2
    exit 1
fi
if [[ $version = "$pin" ]]; then
    mise lock --check
elif [[ $(printf '%s\n%s\n' "$version" "$pin" | sort -V | head -n 1) = "$version" ]]; then
    echo "error: image mise $version is older than the pinned $pin: roll out the image (wrq-job:current) before this lock is checked" >&2
    exit 1
else
    echo "error: image mise $version is newer than the pinned $pin" >&2
    exit 1
fi
