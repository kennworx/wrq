#!/usr/bin/env bash
# Exercise the actual Compose command without a daemon or a built image.
set -euo pipefail
mkdir -p tmp
scratch=$(mktemp -d "$PWD/tmp/runner-image-runtime-smoke.XXXXXXXX")
trap 'rm -rf "$scratch"' EXIT

# Read services.job.command[0], a literal block. Compose turns $$ into $.
command=$(awk '/^    command:$/ { getline; if ($0 != "      - |") exit 1; block=1; next }
               block && /^        / { print substr($0, 9); next }
               block { exit }
               END { if (!block) exit 1 }' docker.compose/runner-image-smoke.yml)
command=${command//\$\$/\$}
command=${command//\/usr\/local\/bin\/wrq/\"\$FAKE_ROOT\/wrq\"}
command=${command//\/usr\/local\/share\/wrq/\"\$FAKE_ROOT\/share\"}
export FAKE_ROOT="$scratch" SMOKE_COMMIT=0123456789012345678901234567890123456789
export FAKE_COMMIT="$SMOKE_COMMIT"
mkdir -p "$scratch/share/ui/assets"
cp just/scripts/runner-version-manifest.sh "$scratch/share/"
cat > "$scratch/wrq" <<'SH'
#!/bin/sh
case "$*" in
    'version --long') printf 'wrq 0.1.0-g%s (protocol 5)\n' "$FAKE_COMMIT" ;;
    'version --check') printf '{"protocol":5,"ledger_schema":2}\n' ;;
    *) exit 64 ;;
esac
SH
chmod +x "$scratch/wrq"
printf '<html></html>\n' > "$scratch/share/ui/index.html"
printf 'export {};\n' > "$scratch/share/ui/assets/index.js"
printf 'version = "0.1.0-g%s"\nprotocol = 5\nledger_schema = 2\n' "$SMOKE_COMMIT" > "$scratch/share/manifest.toml"
sh -exc "$command" > "$scratch/ok.log" 2>&1 || { printf '%s\n' "$(<"$scratch/ok.log")" >&2; exit 1; }

reject() {
    local diagnostic=$1
    shift
    if "$@" sh -exc "$command" > "$scratch/bad.log" 2>&1; then
        printf 'runner image smoke check unexpectedly accepted: %s\n' "$diagnostic" >&2
        exit 1
    fi
    grep -F -- "$diagnostic" "$scratch/bad.log" || { printf '%s\n' "$(<"$scratch/bad.log")" >&2; exit 1; }
}
reject 'Unexpected runner build version:' env FAKE_COMMIT=wrong
rm "$scratch/share/ui/assets/index.js"
reject "$scratch/share/ui/assets/*.js" env
printf 'export {};\n' > "$scratch/share/ui/assets/index.js"
printf 'invalid manifest\n' > "$scratch/share/manifest.toml"
reject 'invalid manifest' env
