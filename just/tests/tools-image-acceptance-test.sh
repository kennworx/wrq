#!/bin/sh
# Local Docker only: three pairs of simultaneous cold installs and three warm runs.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
TOOLS_IMAGE=${IMAGE:-localhost/wrq-job:current}
TOOLS_WORK="$root/tmp/tools-image-acceptance-$$"
TOOLS_VOLUME="wrq-441-acceptance-$$"
project="wrq-441-acceptance-$$"
export TOOLS_IMAGE TOOLS_WORK TOOLS_VOLUME
compose="$root/just/tests/tools-image-compose.yml"
cleanup() {
  docker --context default compose -p "$project" -f "$compose" down >/dev/null 2>&1 || :
  docker --context default volume rm "$TOOLS_VOLUME" >/dev/null 2>&1 || :
  rm -rf "$TOOLS_WORK"
}
trap cleanup EXIT HUP INT TERM
mkdir -p "$TOOLS_WORK"
printf '%s\n' '[tools]' 'node = { version = "22.14.0", postinstall = "mkdir -p /opt/wrq/tools/quint && curl -fsSL https://example.com -o /opt/wrq/tools/quint/probe.html" }' > "$TOOLS_WORK/mise.toml"
printf '%s\n' '#!/bin/sh' 'set -eu' 'start=$(date +%s%N)' 'wrq-tools-install > "/project/$RUN_ID.log" 2>&1' 'end=$(date +%s%N)' 'printf "%s\n" "$(((end-start)/1000000))" > "/project/$RUN_ID.ms"' > "$TOOLS_WORK/run.sh"
docker --context default run --rm -v "$TOOLS_WORK:/project" -w /project -e MISE_TRUSTED_CONFIG_PATHS=/project "$TOOLS_IMAGE" mise lock --platform linux-x64
for round in 1 2 3; do
  docker --context default volume create "$TOOLS_VOLUME" >/dev/null
  docker --context default run --rm -v "$TOOLS_WORK:/project" -v "$TOOLS_VOLUME:/opt/wrq/tools" -w /project \
    -e MISE_TRUSTED_CONFIG_PATHS=/project -e WRQ_TOOLS_MAX_BYTES=42949672960 -e RUN_ID=cold \
    --entrypoint /bin/sh "$TOOLS_IMAGE" /project/run.sh
  grep -F 'wrq-tools-install: installing' "$TOOLS_WORK/cold.log" >/dev/null
  docker --context default volume rm "$TOOLS_VOLUME" >/dev/null
  docker --context default volume create "$TOOLS_VOLUME" >/dev/null
  # Initialise Docker's volume mount before both containers start; no tools are installed.
  docker --context default run --rm -v "$TOOLS_VOLUME:/opt/wrq/tools" --entrypoint true "$TOOLS_IMAGE"
  docker --context default compose -p "$project" -f "$compose" up --no-color
  for service in first second; do
    id=$(docker --context default compose -p "$project" -f "$compose" ps -aq "$service")
    test "$(docker --context default inspect --format '{{.State.ExitCode}}' "$id")" = 0
  done
  count=$(grep -h -c '^wrq-tools-install: installing' "$TOOLS_WORK/first.log" "$TOOLS_WORK/second.log" | awk '{s+=$1} END {print s}')
  test "$count" = 1
  grep -h -F 'wrq-tools-install: waiting for install lock' "$TOOLS_WORK/first.log" "$TOOLS_WORK/second.log" >/dev/null
  docker --context default run --rm -v "$TOOLS_WORK:/project" -v "$TOOLS_VOLUME:/opt/wrq/tools" -w /project \
    -e MISE_TRUSTED_CONFIG_PATHS=/project -e WRQ_TOOLS_MAX_BYTES=42949672960 -e RUN_ID=warm \
    --entrypoint /bin/sh "$TOOLS_IMAGE" /project/run.sh
  if grep -q '^wrq-tools-install: installing' "$TOOLS_WORK/warm.log"; then echo 'warm run installed tools' >&2; exit 1; fi
  docker --context default run --rm -v "$TOOLS_VOLUME:/opt/wrq/tools" --entrypoint sh "$TOOLS_IMAGE" -c 'test -s /opt/wrq/tools/quint/probe.html'
  printf 'round %s cold_ms=%s first_ms=%s second_ms=%s warm_ms=%s\n' "$round" "$(cat "$TOOLS_WORK/cold.ms")" "$(cat "$TOOLS_WORK/first.ms")" "$(cat "$TOOLS_WORK/second.ms")" "$(cat "$TOOLS_WORK/warm.ms")"
  docker --context default compose -p "$project" -f "$compose" down >/dev/null
  docker --context default volume rm "$TOOLS_VOLUME" >/dev/null
done
