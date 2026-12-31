#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
doc=mdbook/operating/tools-volume-isolation.md
[[ -f $doc ]] || { echo "missing tools contract: $doc" >&2; exit 1; }
mkdir -p tmp
work=$(mktemp -d "$PWD/tmp/tools-contract-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin"
source just/tests/tools-fixture-env.sh
cp docker/job-image/wrq-tools-exec "$work/wrq-tools-env" "$work/bin/"
# Check the example's entry order and namespace without invoking a download.
export TRACE="$work/trace"
for tool in wrq-tools-install mise; do
    printf '%s\n' '#!/usr/bin/env bash' \
        'printf "%s %s [%s]\n" "${0##*/}" "$*" "$WRQ_TOOLS_PROJECT" >> "$TRACE"' > "$work/bin/$tool"
    chmod +x "$work/bin/$tool"
done
# Start outside any namespace (the gate itself may already be in wrq's).
clean() { env -i PATH="$work/bin:/usr/bin:/bin" TRACE="$TRACE" "$@"; }
paths=$(clean wrq-tools-exec bash -ec '
    printf "Unset selects \`%s\`\n" "$WRQ_TOOLS_PROJECT"
    for name in MISE_DATA_DIR MISE_CACHE_DIR MISE_STATE_DIR RUSTUP_HOME CARGO_HOME MISE_CARGO_HOME MISE_RUSTUP_HOME WRQ_TOOLS_COMPLETE_DIR; do
        printf "| \`%s\` | \`%s\` |\n" "$name" "${!name}"
    done
    test "${PATH%%:*}" = "$CARGO_HOME/bin"
')
printf '%s\n' "$paths" | while IFS= read -r line; do
    if [[ $line == '| '* ]]; then
        line=${line/"$TEST_VOLUME/projects/default"/'/opt/wrq/tools/projects/<project>'}
    fi
    grep -Fq -- "$line" "$doc" || { echo "missing contract text: $line" >&2; exit 1; }
done

# Read the anchored expression from the actual validator, not its error message.
selector=$(awk -F '=~ \\^|\\$ \\]\\]' '/^valid_project\(/ && NF == 3 { print $2 }' "$work/wrq-tools-env")
[[ -n $selector ]] && grep -Fq "\`$selector\`" "$doc" || { echo "document the selector grammar: $selector" >&2; exit 1; }
status=0
clean WRQ_TOOLS_PROJECT= wrq-tools-exec true > "$work/empty.log" 2>&1 || status=$?
if [[ $status != 64 ]] || ! grep -Fq 'invalid WRQ_TOOLS_PROJECT' "$work/empty.log"; then
    echo "expected the wrapper to refuse an explicitly empty selector (exit 64), got $status" >&2
    exit 1
fi
grep -Fq 'An explicitly empty selector is refused' "$doc"

destination=$(clean WRQ_TOOLS_PROJECT=wrq wrq-tools-exec bash -ec 'printf "%s/registry" "$CARGO_HOME"')
destination="/opt/wrq/tools${destination#"$TEST_VOLUME"}"
for compose in docker.compose/{clippy,runner-version}.yml; do
    grep -Fxq "      - cargo-registry:$destination" "$compose"
done
grep -Fq "\`$destination\`" "$doc"

# Run each documented command in its own clean shell, as Forgejo does.
: > "$TRACE"
awk '/^```bash$/ { block=1; next } /^```$/ { block=0 } block && NF { print }' "$doc" > "$work/steps"
[[ $(wc -l < "$work/steps") == 2 ]]
while IFS= read -r command; do
    clean bash -ec "$command"
done < "$work/steps"
diff -u - "$TRACE" <<'TRACE'
wrq-tools-install --check-env [wrq]
wrq-tools-install  [wrq]
mise exec -- cargo --version [wrq]
wrq-tools-install --check-env [wrq]
wrq-tools-install  [wrq]
mise exec -- rustc --version [wrq]
TRACE
printf 'tools contract matches the wrapper, registry mounts and both independent steps\n'
