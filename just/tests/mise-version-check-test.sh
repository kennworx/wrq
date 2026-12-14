#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work="$(pwd)/tmp/mise-version-check-test-$$"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin"
printf '%s\n' '#!/usr/bin/env bash' 'if [[ "$1" = --version ]]; then echo "${FAKE_VERSION} linux-x64"; exit; fi' '[[ "$1 $2" = "lock --check" ]] || exit 9' 'echo check >> "$FAKE_CALLS"' 'exit "${FAKE_STATUS:-0}"' > "$work/bin/mise"
chmod +x "$work/bin/mise"
export PATH="$work/bin:$PATH" FAKE_CALLS="$work/calls"
pin=$(<just/deps/mise.version)
FAKE_VERSION="$pin" bash just/scripts/mise-version-check.sh > "$work/out"
grep -Fxq check "$work/calls"
if FAKE_VERSION="$pin" FAKE_STATUS=1 bash just/scripts/mise-version-check.sh > "$work/out" 2>&1; then echo 'inconsistent lock accepted' >&2; exit 1; fi
if FAKE_VERSION="$pin" FAKE_STATUS=2 bash just/scripts/mise-version-check.sh > "$work/out" 2>&1; then echo 'missing --check accepted' >&2; exit 1; fi
: > "$work/calls"
if FAKE_VERSION=1.0.0 bash just/scripts/mise-version-check.sh > "$work/out" 2>&1; then echo 'older mise accepted' >&2; exit 1; fi
grep -Fxq "error: image mise 1.0.0 is older than the pinned $pin: roll out the image (wrq-job:current) before this lock is checked" "$work/out"
[[ ! -s "$work/calls" ]]
if FAKE_VERSION=9999.1.1 bash just/scripts/mise-version-check.sh > "$work/out" 2>&1; then echo 'newer mise accepted' >&2; exit 1; fi
if FAKE_VERSION=invalid bash just/scripts/mise-version-check.sh > "$work/out" 2>&1; then echo 'invalid mise accepted' >&2; exit 1; fi
echo 'mise version guard: equal, failures, older and unexpected versions checked'
