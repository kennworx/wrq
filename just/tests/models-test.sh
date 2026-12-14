#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
check="$PWD/just/scripts/models.sh"
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/models-test.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/models/counter" "$work/models/second"
cat <<'EOF' > "$work/models/counter/counter.qnt"
module counter {
  var count: int
  action init = count' = 0
  action step = count' = if (count < 3) count + 1 else 0
  val inv_safety = 0 <= count and count <= 3
}
EOF
cd "$work"
bash "$check"

write_second() {
    printf 'module second {\n  var x: int\n  action init = x\x27 = %s\n  action step = x\x27 = x + 1\n  val inv_safety = %s\n}\n' "$1" "$2" > models/second/second.qnt
}

write_second true 'x >= 0'
if bash "$check" > failure.log 2>&1; then
    echo 'type error in the second model passed' >&2
    exit 1
fi
grep -F 'Typechecking models/second/second.qnt' failure.log
grep -Fi 'typechecking failed' failure.log
if grep -F 'Simulating models/second/second.qnt' failure.log; then
    echo 'simulation ran after typecheck failed' >&2
    exit 1
fi

write_second 0 'x < 1'
if bash "$check" > failure.log 2>&1; then
    echo 'invariant violation passed' >&2
    exit 1
fi
grep -F 'Simulating models/second/second.qnt' failure.log
grep -Fi 'invariant violated' failure.log

# Give the initializer a well-typed assignment that can never produce a state.
printf '%s\n' 'module second {' '  var x: int' "  action init = all { x' = 0, false }" \
    "  action step = x' = x + 1" '  val inv_safety = false' '}' > models/second/second.qnt
if bash "$check" > failure.log 2>&1; then
    echo 'simulation without an initial state passed' >&2
    exit 1
fi
grep -F 'error: simulation produced no initialized trace: models/second/second.qnt' failure.log

rm -r models/counter models/second
if bash "$check" > failure.log 2>&1; then
    echo 'empty model directory passed' >&2
    exit 1
fi
grep -F 'no models found' failure.log
echo 'models-test: passing counter, type error, failed invariant, no initial state and empty suite'
