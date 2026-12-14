#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
. just/scripts/image-version.sh
version=0.1.0-1795514291
[[ $(versioned_tag wrq-runner "$version") = wrq-runner:0.1.0-1795514291 ]]
image_labels "$version" abc
[[ ${image_label_args[*]} = '--label wrq.managed=true --label wrq.version=0.1.0-1795514291 --label wrq.image.content=abc' ]]
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/image-version-unit-XXXXXX")
trap 'rm -rf "$work"' EXIT
printf '%s\n' '#!/usr/bin/env bash' 'set -e' 'if [[ "$*" = "config show --json" ]]; then echo "{\"runner\":{\"value\":\"target-runner\"}}"; exit; fi' '[[ "$XDG_CONFIG_HOME" != "$ORIGINAL_CONFIG" && "$WRQ_RUNNER_CONTAINER" = target-runner && -z "${WRQ_URL:-}" ]]' 'if [[ "$*" = "--context build-host version --runner --long" && "${OLD_CLIENT:-}" ]]; then echo "error: unexpected argument '\''--long'\'' found" >&2; exit 2; fi' 'if [[ ${OLD_CLIENT:-} ]]; then [[ "$*" = "--context build-host version --runner" ]]; else [[ "$*" = "--context build-host version --runner --long" ]]; fi' 'echo "runner $FULL_VERSION (protocol 5)"' > "$work/wrq"
chmod +x "$work/wrq"
full=$version-4855e72
for old in '' 1; do
    [[ $(OLD_CLIENT="$old" FULL_VERSION="$full" ORIGINAL_CONFIG="$work" XDG_CONFIG_HOME="$work" WRQ_URL=https://other WRQ_BIN="$work/wrq" image_version build-host) = "$full" ]]
done
[[ $(WRQ_IMAGE_VERSION=0.1.0-123 image_version) = 0.1.0-123 ]]
printf '%s\n' '#!/usr/bin/env bash' 'if [[ "$*" = "config show --json" ]]; then echo "{\"runner\":{\"value\":\"target-runner\"}}"; else echo "unexpected output"; fi' > "$work/wrq"
if WRQ_BIN="$work/wrq" image_version build-host >"$work/out" 2>"$work/err"; then
    echo 'invalid runner version accepted' >&2; exit 1
fi
grep -Fxq "error: cannot read the wrq version from 'wrq version' output: unexpected output" "$work/err"
echo 'image-version-test: tags, labels and runner version checked'
