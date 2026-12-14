#!/usr/bin/env bash
# Exercise the short model check without a native Quint installation.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$root/tmp"
scratch=$(mktemp -d "$root/tmp/models-test.XXXXXXXX")
trap 'rm -rf "$scratch"' EXIT
cd "$scratch"
mkdir -p models/fake bin
: > models/fake/fake.qnt
export PATH="$PWD/bin:$PATH"
cat > bin/quint <<'FAKE'
#!/usr/bin/env bash
set -eu
[[ $1 == run ]] || exit 0
printf 'attempt\n' >> calls
if [[ ! -f /dev/stdout ]]; then
    echo 'simulator output is not going to a regular file' >&2
    exit 2
fi
if [[ $scenario == violation ]]; then
    printf 'Counterexample: inv_safety violated\n[State 0]\n'
    exit 1
fi
if [[ $scenario == empty || ! -e tried ]]; then
    touch tried
    printf 'simulator stopped before emitting a trace\n'
    exit 0
fi
printf 'Trace length statistics: max=2, min=2, average=2.00\n'
FAKE
chmod +x bin/quint

check() {
    local scenario=$1 expected=$2 attempts=$3 status=0
    rm -f tried calls
    scenario=$scenario bash "$root/just/scripts/models.sh" > output 2>&1 || status=$?
    if [[ $status != "$expected" ]] || [[ $(wc -l < calls) -ne $attempts ]]; then
        printf 'FAIL %s: expected exit %s and %s attempt(s); got exit %s\n' \
            "$scenario" "$expected" "$attempts" "$status" >&2
        cat output >&2
        return 1
    fi
    case $scenario in
        violation) grep -F 'Counterexample: inv_safety violated' output ;;
        recovery|empty)
            grep -F 'retrying once' output
            grep -F 'simulator stopped before emitting a trace' output
            if [[ $scenario == empty ]]; then
                grep -F 'exit 0 after retry' output
            else
                grep -F 'Model passed:' output
            fi
            ;;
    esac
}

check recovery 0 2
check empty 1 2
check violation 1 1
printf 'models: 3 fake cases passed\n'
