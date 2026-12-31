#!/usr/bin/env bash
set -euo pipefail
mkdir -p tmp
scratch=$(mktemp -d "$PWD/tmp/github-gate-status.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
export CAPTURE="$scratch" PATH="$scratch:$PATH"
export GITHUB_SHA=1234567890abcdef1234567890abcdef12345678
export GITHUB_API_URL=https://api.example.invalid/prefix/
export GITHUB_SERVER_URL=https://web.example.invalid/ GITHUB_REPOSITORY=example/project
export GITHUB_RUN_ID=9001 GITHUB_TOKEN=fake-github-token

cat >"$scratch/curl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" >"$CAPTURE/args"
[[ ! -v GITHUB_TOKEN ]]
cat >"$CAPTURE/header"
printf '%s' "${HTTP_CODE:-201}"
EOF
chmod +x "$scratch/curl"

# Use the exact publisher shared by the workflow's pending and result steps.
awk '/^      PUBLISH_GATE_STATUS: &publish \|$/ { block = 1; next }
     block && /^        / { print substr($0, 9); next }
     block { exit }' .github/workflows/gate-main.yml >"$scratch/publisher.sh"
[[ -s "$scratch/publisher.sh" ]]
publish() { bash -euo pipefail "$scratch/publisher.sh" "$1"; }

for state in pending success failure; do
    publish "$state"
    mapfile -t args <"$scratch/args"
    [[ ${args[-1]} == "https://api.example.invalid/prefix/repos/example/project/statuses/$GITHUB_SHA" ]]
    [[ $(<"$scratch/header") == 'Authorization: Bearer fake-github-token' ]]
    grep -Fxq -- '@-' "$scratch/args"
    grep -Fxq -- '--data' "$scratch/args"
    grep -Fxq 'Accept: application/vnd.github+json' "$scratch/args"
    grep -Fxq 'Content-Type: application/json' "$scratch/args"
    if grep -Fq "$GITHUB_TOKEN" "$scratch/args"; then
        echo 'status credential found in curl arguments' >&2
        exit 1
    fi
    grep '^{.*}$' "$scratch/args" | jq -e --arg state "$state" '
        .context == "gate/main" and .state == $state
        and .description == ({pending: "Gate running on the pushed main head",
            success: "Gate passed on the pushed main head",
            failure: "Gate failed on the pushed main head"}[$state])
        and .target_url == "https://web.example.invalid/example/project/actions/runs/9001"' >/dev/null
done

for code in 403 422; do
    if HTTP_CODE=$code publish failure >"$scratch/error" 2>&1; then
        printf 'unexpected success for HTTP %s\n' "$code" >&2
        exit 1
    fi
    grep -Fq "failure for $GITHUB_SHA (HTTP $code)" "$scratch/error"
done

rm "$scratch/args"
if GITHUB_SHA=main publish pending >"$scratch/error" 2>&1; then exit 1; fi
grep -Fq 'expected a full pushed commit SHA' "$scratch/error"
[[ ! -e "$scratch/args" ]]

# Run the shared checkout against a local Git repository.
awk '/^        id: checkout$/ { gate = 1 }
     gate && /^        run: \|$/ { block = 1; next }
     block && /^          / { print substr($0, 11); next }
     block { exit }' .github/workflows/gate-main.yml >"$scratch/gate.sh"
printf '%s\n' 'bash just/scripts/clippy-entry.sh gate' >>"$scratch/gate.sh"
[[ -s "$scratch/gate.sh" ]]
export GIT_CONFIG_GLOBAL="$scratch/gitconfig" GIT_CONFIG_NOSYSTEM=1
remote="$scratch/example/project.git"
git init -q "$remote"
# The local upload process inherits the forced ownership check, but not the
# per-command config of the fetching process. Trust only the fixture remote here.
git config --global --add safe.directory "$remote/.git"
mkdir -p "$remote/just/scripts"
cat >"$remote/just/scripts/clippy-entry.sh" <<'EOF'
set -euo pipefail
[[ $1 == gate && ! -v CHECKOUT_TOKEN ]]
[[ $(git config --get-all safe.directory) == "$(printf '%s\n%s' "$CAPTURE/example/project.git/.git" "$GITHUB_WORKSPACE")" ]]
[[ $(git config --get fetch.prune) == false ]]
[[ $GIT_CONFIG_COUNT == 1 && ! -v GIT_CONFIG_VALUE_1 ]]
[[ $(git rev-parse HEAD) == "$GITHUB_SHA" ]]
if git symbolic-ref -q HEAD || git config --local --get-regexp '^http\..*\.extraheader$'; then exit 1; fi
printf '%s\n' "$GITHUB_SHA" >"$CAPTURE/gated"
EOF
git -C "$remote" add just
git -C "$remote" -c user.name=Test -c user.email=test@example.invalid commit --quiet -m fixture
sha=$(git -C "$remote" rev-parse HEAD)
workspace="$scratch/work space"
mkdir "$workspace"
(
    cd "$workspace"
    GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=fetch.prune GIT_CONFIG_VALUE_0=false \
        GIT_TEST_ASSUME_DIFFERENT_OWNER=1 CHECKOUT_TOKEN=fake GITHUB_WORKSPACE="$workspace" \
        GITHUB_SHA="$sha" GITHUB_SERVER_URL="file://$scratch" bash -eo pipefail "$scratch/gate.sh"
)
[[ $(<"$scratch/gated") == "$sha" ]]
