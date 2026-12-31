#!/usr/bin/env bash
set -euo pipefail
mkdir -p tmp
scratch=$(mktemp -d "$PWD/tmp/gate-main-status.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
export CAPTURE="$scratch" PATH="$scratch:$PATH"
export GITHUB_SHA=1234567890abcdef1234567890abcdef12345678
export GITHUB_SERVER_URL=https://github.invalid GITHUB_API_URL=https://api.github.invalid
export GITHUB_REPOSITORY=team/wrq GITHUB_RUN_ID=42 GITHUB_TOKEN=test-token
export GITHUB_WORKSPACE="$scratch/work"
cat >"$scratch/curl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" >"$CAPTURE/args"
cat >"$CAPTURE/header"
printf '%s' "${HTTP_CODE:-201}"
EOF
chmod +x "$scratch/curl"
# Read the literal shell blocks exercised by the workflow, without starting a runner.
workflow=.github/workflows/gate-main.yml
awk '/^      PUBLISH_GATE_STATUS: &publish \|$/ { block = "publisher"; spaces = 8; next }
     /^        id: pending$/ { step = "pending"; pending = NR }
     /^      - uses:/ { external_action = 1 }
     /^        id: checkout$/ { step = "gate"; gate = NR }
     /^      - name: Publish the gate result$/ { step = "result" }
     /^        run: \|$/ && step { block = step; spaces = 10; next }
     /^        run: / && step == "pending" { print substr($0, 14) > (dir "/pending.sh"); next }
     block && substr($0, 1, spaces) ~ /^ +$/ { print substr($0, spaces+1) > (dir "/" block ".sh"); next }
     { block = "" }
     END { if (external_action || !(pending && gate > pending)) {
         print "expected a gate run step after pending, without external action preparation" > "/dev/stderr"; exit 1
     } }' \
     dir="$scratch" "$workflow"
export PUBLISH_GATE_STATUS=$(<"$scratch/publisher.sh")
publish() { bash -euo pipefail "$scratch/publisher.sh" "$1"; }
assert_no_token() {
    if grep -Fq "$GITHUB_TOKEN" "$1"; then
        printf 'unexpected status credential in %s\n' "$1" >&2
        exit 1
    fi
}
for state in pending success failure; do
    publish "$state"
    mapfile -t args <"$scratch/args"
    [[ ${args[0]} == -q ]]
    [[ ${args[-1]} == "https://api.github.invalid/repos/team/wrq/statuses/$GITHUB_SHA" ]]
    [[ $(<"$scratch/header") == 'Authorization: Bearer test-token' ]]
    assert_no_token "$scratch/args"
    grep '^{.*}$' "$scratch/args" | jq -e --arg state "$state" '
        .context == "gate/main" and .state == $state
        and .target_url == "https://github.invalid/team/wrq/actions/runs/42"' >/dev/null
done
if HTTP_CODE=403 publish success >"$scratch/error" 2>&1; then exit 1; fi
grep -Fq 'HTTP 403' "$scratch/error"
assert_no_token "$scratch/error"
rm "$scratch/args"
if GITHUB_TOKEN= publish pending >"$scratch/error" 2>&1; then exit 1; fi
if GITHUB_SHA=main publish success >"$scratch/error" 2>&1; then exit 1; fi
if publish cancelled >"$scratch/error" 2>&1; then exit 1; fi
[[ ! -e "$scratch/args" ]]

# Pending and checkout-failure publication must work in an empty workspace.
posted() { grep '^{.*}$' "$scratch/args" | jq -e --arg state "$1" '.context == "gate/main" and .state == $state' >/dev/null; }
(
    mkdir "$scratch/work"
    cd "$scratch/work"
    export GIT_CONFIG_GLOBAL="$scratch/gitconfig" GIT_CONFIG_NOSYSTEM=1
    bash -e ../pending.sh
    posted pending
    if env -u GITHUB_TOKEN LC_ALL=C CHECKOUT_TOKEN=fake GITHUB_SERVER_URL="file://$scratch/missing" \
        bash -e ../gate.sh >../checkout-error 2>&1; then exit 1; fi
    grep -Fq 'does not appear to be a git repository' ../checkout-error
    GATE_OUTCOME=failure E2E_OUTCOME=success bash -e ../result.sh
    posted failure
    for result in failure cancelled skipped; do
        GATE_OUTCOME=success E2E_OUTCOME=$result bash -e ../result.sh
        posted failure
    done
    GATE_OUTCOME=success E2E_OUTCOME=success bash -e ../result.sh
    posted success
)
