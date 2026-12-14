#!/usr/bin/env bash
# Print the host config's `[tla]` engine identities, computed from the repo pins, as the two TOML
# lines `tlx_rev = "..."` and `jar_version = "..."`. `just runner-up` loads them into the host
# config; `docker.compose/TLA.md` states the same values for the current pins. The Quint pin
# (`just/deps/quint.rev`, with `just/deps/apalache.version`) needs no key: the client carries it into the identity.
#
# `jar_version` is `wrq_core::jar_version` over the pinned hashes: the SHA-256 of one line
# `<jar name> <jar hash>` per jar, in `wrq_core::JARS` order. Run from anywhere.
set -euo pipefail
cd "$(dirname "$0")/../.."

die() { printf 'engine-identity: %s\n' "$1" >&2; exit 1; }

for pin in just/deps/tlx.rev docker.compose/jars.sha256; do
    [ -f "$pin" ] || die "pin file missing: $pin"
done

tlx_rev=$(tr -d '[:space:]' < just/deps/tlx.rev)
[ -n "$tlx_rev" ] || die "pin file is empty: just/deps/tlx.rev"

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum | awk '{print $1}'
    else shasum -a 256 | awk '{print $1}'; fi
}

lines=
for jar in tla2tools.jar CommunityModules-deps.jar; do
    hash=$(awk -v jar="$jar" '$2 == jar { print $1 }' docker.compose/jars.sha256)
    [[ $hash =~ ^[0-9a-f]{64}$ ]] || die "docker.compose/jars.sha256 has no SHA-256 for $jar"
    lines+="$jar $hash"$'\n'
done
jar_version=$(printf '%s' "$lines" | sha256)

printf 'tlx_rev = "%s"\njar_version = "%s"\n' "$tlx_rev" "$jar_version"
