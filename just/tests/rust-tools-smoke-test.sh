#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d "$PWD/tmp/rust-smoke-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/bin"
printf '#!/bin/sh\nexit 0\n' > "$work/bin/wrq-tools-install"
printf '%s\n' '#!/bin/sh' 'export RUSTUP_HOME="$SMOKE_RUSTUP_HOME"' 'exec "$@"' > "$work/bin/wrq-tools-exec"
printf '#!/bin/sh\nshift 2\nprintf "%%s\\n" "$*" >> "$SMOKE_CALLS"\n' > "$work/bin/mise"
for tool in llvm-cov llvm-profdata; do
    printf '#!/bin/sh\nprintf "%%s\\n" "$(basename "$0") $*" >> "$SMOKE_CALLS"\n' > "$work/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/bin/$tool"
done
chmod +x "$work/bin/"* "$work/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/bin/"*
grep -Fx 'ENTRYPOINT ["wrq-tools-exec"]' just/tests/rust-tools-smoke/Dockerfile >/dev/null
command=$(grep '^CMD ' just/tests/rust-tools-smoke/Dockerfile | cut -c5- | jq -r '.[2]')
printf '1.99.1\n' > "$work/rust.version"
cd "$work"
unset RUSTUP_HOME
SMOKE_CALLS="$work/calls" SMOKE_RUSTUP_HOME="$work/rustup" PATH="$work/bin:$PATH" wrq-tools-exec bash -c "$command"
for tool in rustc cargo clippy-driver rustfmt llvm-cov llvm-profdata; do grep -Fx "$tool --version" "$work/calls" >/dev/null; done
test "$(wc -l < "$work/calls")" = 6
printf 'Rust smoke version calls passed\n'
