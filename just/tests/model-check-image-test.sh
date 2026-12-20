#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
mkdir -p tmp
work="$(mktemp -d "$PWD/tmp/model-check-image-test-XXXXXX")"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/jars"
printf 'wrong jar\n' > "$work/jars/tla2tools.jar"
cat > "$work/bin/docker" <<'EOF'
#!/usr/bin/env bash
case "$*" in
    *'image inspect'*) exit 1 ;;
    *'image ls'*) exit 0 ;;
    *' build '*) touch "$BUILD_MARKER" ;;
esac
EOF
chmod +x "$work/bin/docker"
export BUILD_MARKER="$work/built" WRQ_IMAGE_VERSION=0.1.0-1795514291
expected="$(awk 'NR == 1 {print $1}' docker.compose/jars.sha256)"
actual="$(shasum -a 256 "$work/jars/tla2tools.jar" | awk '{print $1}')"
if PATH="$work/bin:$PATH" bash just/scripts/model-check-image.sh "$work/jars" >"$work/output" 2>&1; then
    printf 'mismatched jar was accepted\n' >&2; exit 1
fi
for text in tla2tools.jar "$expected" "$actual"; do
    grep -Fq "$text" "$work/output" || { cat "$work/output" >&2; exit 1; }
done
rm "$work/jars/tla2tools.jar"
if PATH="$work/bin:$PATH" WRQ_JARS="$work/jars" bash just/scripts/model-check-image.sh >"$work/output" 2>&1; then
    printf 'missing jar was accepted\n' >&2; exit 1
fi
for text in tla2tools.jar "$work/jars" 'docker'; do
    grep -Fq "$text" "$work/output" || { cat "$work/output" >&2; exit 1; }
done
test ! -e "$BUILD_MARKER"
printf 'model-check-image-test: mismatched and missing jars refused before build\n'
