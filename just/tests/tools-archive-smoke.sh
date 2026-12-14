#!/usr/bin/env bash
# Run against a candidate image before promoting it; the volume is private to this smoke.
set -euo pipefail
image=${1:?candidate image}
context=${2:-default}
volume="wrq-822-archive-$$"
trap 'docker --context "$context" volume rm "$volume" >/dev/null 2>&1 || :' EXIT
docker --context "$context" volume create --label wrq.managed=true --label wrq.component=test "$volume" >/dev/null
docker --context "$context" run --rm --label wrq.managed=true --label wrq.component=test --cap-drop FOWNER -v "$volume:/opt/wrq/tools" --entrypoint bash "$image" -c '
  set -eu
  cd /opt/wrq/tools
  mkdir source extracted
  printf tool > source/tool
  tar --owner=12345 --group=12345 -cf tool.tar -C source tool
  tar -xf tool.tar -C extracted
  test "$(stat -c %u extracted/tool)" = "$(id -u)"
  chmod +x extracted/tool
  test -x extracted/tool
'
printf 'archive ownership and chmod passed\n'
