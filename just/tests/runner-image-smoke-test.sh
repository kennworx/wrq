#!/usr/bin/env bash
# Exercise the opt-in submission boundary without contacting a coordinator.
set -euo pipefail
root=$(pwd)
mkdir -p tmp
scratch=$(mktemp -d "$root/tmp/runner-image-smoke-test.XXXXXXXX")
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/project/just/deps"
cd "$scratch/project"
git init -q
git remote add origin https://git.example/wrq.git
printf 'committed\n' > input
printf 'registry.example/rust@sha256:%064d\n' 123 > just/deps/runner-rust-image
printf 'registry.example/docker@sha256:%064d\n' 456 > just/deps/runner-docker-image
printf 'registry.example/debian@sha256:%064d\n' 789 > just/deps/runner-runtime-image
git add .
git -c user.name=Test -c user.email=test@example.org commit -qm fixture
export EXPECTED_COMMIT
EXPECTED_COMMIT=$(git rev-parse HEAD)
printf 'edited\n' > input
printf 'not committed\n' > stray
printf 'edited pin\n' > just/deps/runner-rust-image

export WRQ_BIN="$scratch/wrq"
cat > "$WRQ_BIN" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
[ "$1" = submit ] && [ "$2" = -f ] && [ "$4" = runner-image-smoke ] && [ "$#" = 4 ]
[ "$(git rev-parse HEAD)" = "$EXPECTED_COMMIT" ]
[ "$(git config remote.origin.url)" = https://git.example/wrq.git ]
[ "$(<input)" = committed ]
[ ! -e stray ]
grep -Fxq 'compose = "docker.compose/runner-image-smoke.yml"' "$3"
grep -Fxq "SMOKE_COMMIT = \"$EXPECTED_COMMIT\"" "$3"
grep -Fxq "$(printf 'SMOKE_RUST_IMAGE = "registry.example/rust@sha256:%064d"' 123)" "$3"
grep -Fxq "$(printf 'SMOKE_DOCKER_IMAGE = "registry.example/docker@sha256:%064d"' 456)" "$3"
grep -Fxq "$(printf 'SMOKE_RUNTIME_IMAGE = "registry.example/debian@sha256:%064d"' 789)" "$3"
printf 'smoke-job-id\n'
SH
chmod +x "$WRQ_BIN"
[ "$(bash "$root/just/scripts/runner-image-smoke.sh")" = smoke-job-id ]
[ -z "$(ls -A tmp)" ]
if WRQ_BIN="$scratch/missing-wrq" bash "$root/just/scripts/runner-image-smoke.sh" > "$scratch/no-wrq.log" 2>&1; then
    echo 'runner-image-smoke: submission succeeded without a client' >&2
    exit 1
fi
grep -F 'runner-image-smoke: wrq client not found' "$scratch/no-wrq.log"

cd "$root"
bash just/tests/runner-image-runtime-smoke-test.sh
