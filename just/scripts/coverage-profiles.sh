#!/usr/bin/env bash
# Check each raw profile before cargo-llvm-cov merges the directory.
set -euo pipefail
profiles=$1
if [[ -n ${LLVM_PROFDATA:-} ]]; then
  profdata=$LLVM_PROFDATA
elif command -v llvm-profdata >/dev/null 2>&1; then
  profdata=$(command -v llvm-profdata)
else
  profdata="$(rustc --print target-libdir)/../bin/llvm-profdata"
fi
if ! "$profdata" --version >/dev/null 2>&1; then
  echo "coverage: cannot run llvm-profdata: $profdata" >&2
  exit 1
fi
shopt -s nullglob
files=("$profiles"/*.profraw)
declare -A seen=() good=()
dropped=()
valid=0
if ((${#files[@]})); then
  for file in "${files[@]}"; do
    name=${file##*/}
    if [[ ! $name =~ ^wrq-([0-9]+)-([0-9]+_[0-9]+)\.profraw$ ]]; then
      echo "coverage: unrecognized profile filename: $file" >&2
      exit 1
    fi
    seen[${BASH_REMATCH[2]}]=1
  done
  jobs=$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4)
  while IFS=$'\t' read -r status file; do
    name=${file##*/}
    [[ $name =~ ^wrq-([0-9]+)-([0-9]+_[0-9]+)\.profraw$ ]]
    pid=${BASH_REMATCH[1]}
    binary=${BASH_REMATCH[2]}
    if [[ $status == ok ]]; then
      good[$binary]=1
      ((valid+=1))
    else
      printf 'coverage: corrupt profile %s (pid %s, binary signature %s)\n' "$file" "$pid" "$binary" >&2
      dropped+=("$file")
    fi
  done < <(
    printf '%s\0' "${files[@]}" | xargs -0 -P "$jobs" -n 1 bash -c '
      if "$1" show "$2" >/dev/null 2>&1; then
        printf "ok\t%s\n" "$2"
      else
        printf "bad\t%s\n" "$2"
      fi
    ' _ "$profdata"
  )
fi
missing=0
for binary in "${!seen[@]}"; do
  if [[ ! ${good[$binary]+yes} ]]; then
    printf 'coverage: binary signature %s has no valid profile\n' "$binary" >&2
    ((missing+=1))
  fi
done
printf 'coverage: %s valid, %s dropped, %s binaries with none\n' "$valid" "${#dropped[@]}" "$missing"
if ((valid == 0)); then
  echo 'coverage: no valid raw profiles remain' >&2
  exit 1
fi
((missing == 0)) || exit 1
if ((${#dropped[@]})); then
  rm -- "${dropped[@]}"
fi
