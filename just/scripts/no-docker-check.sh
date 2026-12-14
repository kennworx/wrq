#!/usr/bin/env bash
# No test of the gate reaches a real Docker. A test file (under a crate's `tests/`, or a `*_tests.rs`) outside the
# `e2e` set (a file whose name has `e2e` in it: only `just e2e` runs those) names no Docker socket and no `DOCKER_HOST`,
# and runs `docker` only where it holds a mock engine (`MockEngine` or `MockSocketServer`). Each file
# of just/lib/docker-text.txt is let through for the reason it gives there.
# `no-docker-check.sh [root]` checks the tree at root (default: this checkout).
set -euo pipefail
cd "${1:-${BASH_SOURCE[0]%/*}/../..}"
allowed="$(sed 's/[[:space:]]*#.*//; /^$/d' just/lib/docker-text.txt)"
found=0
report() {
    local file="$1" pattern="$2" what="$3" line
    while IFS=: read -r line _; do
        echo "error: $file:$line: $what outside the e2e set"
        found=$((found + 1))
    done < <(grep -nE "$pattern" "$file" || true)
}
while IFS= read -r file; do
    case "${file##*/}" in *e2e*) continue ;; esac
    ! grep -qxF -- "$file" <<<"$allowed" || continue
    report "$file" 'podman\.sock|docker\.sock|DOCKER_HOST' 'the Docker socket or DOCKER_HOST'
    grep -qE 'MockEngine|MockSocketServer' "$file" || report "$file" 'Command::new\("docker"\)|"docker",' 'a docker command without the fake,'
done < <(find crates -type f -name '*.rs' \( -path '*/tests/*' -o -name '*_tests.rs' \) | sort)
if [ "$found" -gt 0 ]; then
    echo "error: $found line(s) of the gate's tests reach for a real Docker: put the test on the fake or in the e2e set"
    exit 1
fi
echo 'no test outside the e2e set reaches a real Docker'
