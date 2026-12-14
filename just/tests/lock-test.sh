#!/usr/bin/env bash
# lock-check.sh passes on a current Cargo.lock and fails on a stale one, in a throwaway workspace (path dependencies only).
set -euo pipefail
cd "$(dirname "$0")/../.."
check="$PWD/just/scripts/lock-check.sh"
mkdir -p tmp
work=$(mktemp -d ./tmp/lock-test.XXXXXX)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/a/src" "$work/b/src"
printf '[workspace]\nmembers = ["a", "b"]\nresolver = "2"\n' >"$work/Cargo.toml"
printf '[package]\nname = "a"\nversion = "0.1.0"\nedition = "2021"\n' >"$work/a/Cargo.toml"
printf '[package]\nname = "b"\nversion = "0.1.0"\nedition = "2021"\n' >"$work/b/Cargo.toml"
: >"$work/a/src/lib.rs"
: >"$work/b/src/lib.rs"
(cd "$work" && cargo generate-lockfile --offline --quiet)
(cd "$work" && bash "$check")
# Add a dependency without updating the lock: the stale state of main at a302db3.
printf '\n[dependencies]\nb = { path = "../b" }\n' >>"$work/a/Cargo.toml"
if (cd "$work" && bash "$check") >"$work/stale.out" 2>&1; then
    echo 'FAIL lock-check: a stale Cargo.lock passed'
    exit 1
fi
grep -Fq 'cannot update the lock file' "$work/stale.out"
(cd "$work" && cargo generate-lockfile --offline --quiet)
(cd "$work" && bash "$check")
echo 'lock-test: current lock passed, stale lock failed, regenerated lock passed'
