#!/usr/bin/env bash
set -euo pipefail
# The gate must inspect cargo-llvm-cov's target, not Cargo's parent target directory.
grep -F 'target_dir=${CARGO_LLVM_COV_TARGET_DIR:-$target_dir/llvm-cov-target}' justfile >/dev/null
work=$(mktemp -d "${PWD}/tmp/coverage-profiles.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/profiles" "$work/bin"
printf '%s\n' '#!/usr/bin/env bash' '[[ $1 == --version ]] && exit 0' '[[ $(<"${@: -1}") == good ]]' > "$work/bin/llvm-profdata"
chmod +x "$work/bin/llvm-profdata"
export LLVM_PROFDATA="$work/bin/llvm-profdata"
printf good > "$work/profiles/wrq-123-111_0.profraw"
printf truncated > "$work/profiles/wrq-456-111_0.profraw"
bash just/scripts/coverage-profiles.sh "$work/profiles" > "$work/log" 2>&1
grep -F 'wrq-456-111_0.profraw' "$work/log"
test -f "$work/profiles/wrq-123-111_0.profraw"
test ! -f "$work/profiles/wrq-456-111_0.profraw"
printf truncated > "$work/profiles/wrq-789-222_0.profraw"
if bash just/scripts/coverage-profiles.sh "$work/profiles" > "$work/log" 2>&1; then
  echo 'expected failure for binary without valid profiles' >&2; exit 1
fi
grep -F '222_0' "$work/log"
printf truncated > "$work/profiles/wrq-789-222_0.profraw"
rm "$work/profiles/wrq-123-111_0.profraw"
if bash just/scripts/coverage-profiles.sh "$work/profiles" > "$work/log" 2>&1; then
  echo 'expected failure without a valid profile' >&2; exit 1
fi
grep -F '222_0' "$work/log"
grep -F 'no valid raw profiles' "$work/log"
