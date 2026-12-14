#!/usr/bin/env bash
set -euo pipefail
root="${1:-/opt/wrq}"
version="$(cat "$root/apalache.version")"
test -x "$root/quint-home/apalache-dist-$version/apalache/bin/apalache-mc" || {
    printf 'error: Apalache %s distribution is missing or not executable\n' "$version" >&2
    exit 1
}
