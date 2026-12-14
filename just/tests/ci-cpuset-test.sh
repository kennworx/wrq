#!/usr/bin/env bash
# No default CPU set in the CI scripts includes an id from 0 to 3, which the owner reserves on pve
#. It reads every `WRQ_CI_CPUSET:-<list>` default in just/ and docker.compose/, and the default
# column of the WRQ_CI_CPUSET row in just/README.md, and expects the image build script's default.
set -euo pipefail
cd "$(dirname "$0")/../.."
fail() { echo "ci-cpuset-test: $*" >&2; exit 1; }
# Print each id of a CPU list such as 4-7,12, one per line.
expand() {
    local part
    for part in ${1//,/ }; do
        if [[ "$part" == *-* ]]; then seq "${part%-*}" "${part#*-}"; else echo "$part"; fi
    done
}
checked=0
first=
check() {
    local where="$1" list="$2" id
    [[ "$list" =~ ^[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*$ ]] || fail "$where: default '$list' is not a CPU list"
    for id in $(expand "$list"); do
        [ "$id" -ge 4 ] || fail "$where: default CPU set $list includes id $id (0 to 3 are reserved)"
    done
    [ -n "$first" ] || first="$list"
    [ "$list" = "$first" ] || fail "$where: default CPU set $list differs from $first"
    checked=$((checked + 1))
}
while IFS= read -r hit; do
    check "${hit%:*}" "${hit##*:-}"
done < <(grep -rnoE --exclude=ci-cpuset-test.sh 'WRQ_CI_CPUSET:-[0-9,-]+' just docker.compose | sed 's/^\([^:]*:[0-9]*\):.*:-/\1:-/')
[ "$checked" -ge 1 ] || fail "found no image build CPU set default"
readme="$(awk -F'|' '/^\| `WRQ_CI_CPUSET`/ { gsub(/[ `]/, "", $3); print $3 }' just/README.md)"
[ -n "$readme" ] || fail 'just/README.md has no WRQ_CI_CPUSET row'
check just/README.md "$readme"
echo "ci-cpuset-test: $checked default CPU sets agree on $first and avoid ids 0 to 3"
