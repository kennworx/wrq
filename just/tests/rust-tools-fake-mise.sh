#!/usr/bin/env bash
set -euo pipefail
source "$TEST_MISE_PREFLIGHT"
if [[ ${1:-} == exec ]]; then
  [[ ${MISE_AUTO_INSTALL:-} == false && ${MISE_NOT_FOUND_AUTO_INSTALL:-} == false ]] || { echo 'mise auto-install was not disabled' >&2; exit 1; }
fi
TEST_ROOT=${TEST_ROOT:-${CARGO_HOME%/cargo}}
entry="$TEST_ROOT/mise/data/installs/rust/1.99.1"
if [[ -L $entry && $(readlink "$entry") == "$TEST_ROOT/cargo/bin" ]]; then cargo_bin=$entry; else cargo_bin=$entry/bin; fi
case "$*" in
  'env --json-extended')
    if [[ -f $TEST_PROJECT/env-removes-directory ]]; then rm -rf "$entry"; rm -f "${entry%/*}/latest"; exit 42; fi
    if [[ -f $TEST_PROJECT/env-removes-rust ]]; then rm -f "$entry"; fi
    if [[ -n ${TEST_MISE_OVERRIDE:-} ]]; then
      jq -n --arg key "$TEST_MISE_OVERRIDE" '{($key): {value: "", source: "mise.toml"}}'
    else
      printf '{}\n'
    fi ;;
  'install --locked --dry-run-code')
    if [[ -f $TEST_PROJECT/stale-removes-entry && ! -f $TEST_ROOT/.wrq-complete/rust-rustfmt-1.99.1 ]]; then rm -f "$entry"; fi
    if [[ -f $TEST_PROJECT/cold-once ]]; then rm "$TEST_PROJECT/cold-once"; exit 1; fi
    test -f "$TEST_PROJECT/installed" && test ! -f "$TEST_PROJECT/force-cold" && { test ! -f "$TEST_PROJECT/with-node" || test -f "$TEST_PROJECT/node-installed"; } ;;
  'exec -- cargo --version')
    if [[ ${REQUIRE_PROBE_LOCK:-0} == 1 ]] && flock -n "$TEST_VOLUME/projects/${WRQ_TOOLS_PROJECT-default}/.install.lock" true; then echo 'probe lock missing' >&2; exit 1; fi
    [[ ! -f $TEST_PROJECT/broken-exec ]] || { echo 'cargo execution diagnostic' >&2; exit 42; }
    test -x "$cargo_bin/cargo" || { echo 'cargo not found by mise' >&2; exit 127; }
    PATH="$cargo_bin:$PATH" TEST_MISE_EXEC=1 cargo --version ;;
  'exec -- cargo fmt --version'|'exec -- cargo clippy --version')
    test -x "$cargo_bin/cargo"
    PATH="$cargo_bin:$PATH" TEST_MISE_EXEC=1 cargo "$4" --version ;;
  'ls --json')
    if [[ -f $TEST_PROJECT/list-failures ]]; then
      count=$(<"$TEST_PROJECT/list-failures")
      if (( count > 0 )); then
        printf '%s\n' "$((count - 1))" > "$TEST_PROJECT/list-failures"
        printf '{partial'
        echo 'listing failed: simulated DNS error' >&2
        exit 1
      fi
    fi
    if [[ -f $TEST_PROJECT/list-always-fails ]]; then
      printf 'attempt\n' >> "$TEST_PROJECT/list-attempts"
      echo 'listing failed: simulated DNS error' >&2; exit 1
    fi
    installed=false; [[ ! -f $TEST_PROJECT/installed || ! -x $cargo_bin/cargo ]] || installed=true
    active=true; [[ ! -f $TEST_PROJECT/inactive-until-installed ]] || active=$installed
    jq -n --arg root "$TEST_ROOT" --argjson installed "$installed" --argjson active "$active" --argjson node "$(if [[ -f $TEST_PROJECT/with-node ]]; then printf true; else printf false; fi)" --argjson node_installed "$(if [[ -f $TEST_PROJECT/node-installed ]]; then printf true; else printf false; fi)" '{rust:[{"version":"1.99.1","active":$active,"installed":$installed,"install_path":($root+"/mise/data/installs/rust/1.99.1")}]} + (if $node then {node:[{"version":"22.14.0","active":$node_installed,"installed":$node_installed,"install_path":($root+"/mise/data/installs/node/22.14.0")}]} else {} end)';;
  'install cargo:https://github.com/example/tool@rev:0123456789012345678901234567890123456789')
    printf '%s\n' "$2" >> "$TEST_PROJECT/installs"
    mkdir -p "$TEST_ROOT/mise/data/installs/cargo-https-github-com-example-tool/rev-0123456789012345678901234567890123456789" ;;
  'install node@22.14.0')
    printf '%s\n' node@22.14.0 >> "$TEST_PROJECT/installs"
    if [[ -f $TEST_PROJECT/remove-other-rust ]]; then rm -f "$TEST_ROOT/mise/data/installs/rust/1.98" "$TEST_ROOT/mise/data/installs/rust/1.98.0"; fi
    if [[ -f $TEST_PROJECT/remove-rust-entries ]]; then
      find "$TEST_ROOT/mise/data/installs/rust" -maxdepth 1 -type l -delete
      if [[ -p $TEST_PROJECT/deleted ]]; then printf 'deleted\n' > "$TEST_PROJECT/deleted"; read -r _ < "$TEST_PROJECT/proceed"; fi
      [[ ! -f $TEST_PROJECT/fail-node ]] || { echo 'node download failed' >&2; exit 1; }
      [[ ! -f $TEST_PROJECT/remove-cargo ]] || rm -f "$TEST_ROOT/cargo/bin/cargo"
    fi
    if [[ -p $TEST_PROJECT/install-ready ]]; then
      printf 'ready\n' > "$TEST_PROJECT/install-ready"
      read -r _ < "$TEST_PROJECT/install-continue"
    fi
    mkdir -p "$TEST_ROOT/mise/data/installs/node/22.14.0/bin"
    printf '#!/bin/sh\necho v22.14.0\n' > "$TEST_ROOT/mise/data/installs/node/22.14.0/bin/node"
    for tool in npm npx; do printf '#!/bin/sh\necho 10.0.0\n' > "$TEST_ROOT/mise/data/installs/node/22.14.0/bin/$tool"; done
    chmod +x "$TEST_ROOT/mise/data/installs/node/22.14.0/bin/"*
    touch "$TEST_PROJECT/node-installed"
    if [[ -f $TEST_PROJECT/replace-latest ]]; then ln -sfn 1.99 "$TEST_ROOT/mise/data/installs/rust/latest"; fi ;;
  'install rust@nightly-2026-11-23')
    grep -A3 '^version = "nightly-2026-11-23"' mise.lock | grep -Fx 'components = "miri,rust-src"' >/dev/null
    grep -A3 '^version = "nightly-2026-11-23"' mise.lock | grep -Fx 'profile = "minimal"' >/dev/null
    dir="$TEST_ROOT/rustup/toolchains/nightly-2026-11-23-x86_64-unknown-linux-gnu"
    mkdir -p "$dir/bin" "$dir/lib/rustlib/src/rust/library"
    touch "$dir/lib/rustlib/src/rust/library/Cargo.toml"
    printf '#!/bin/sh\ncase "$1" in fmt|miri) exec "${0%%/*}/cargo-$1" "$2" ;; *) echo "cargo 1.100.0-nightly" ;; esac\n' > "$dir/bin/cargo"
    printf '#!/bin/sh\nif [ "$1" = --version ]; then echo "rustc 1.100.0-nightly (137d1d494 2026-11-22)"; else test -f "%s/lib/rustlib/$2/lib/libcore-fake.rlib"; fi\n' "$dir" > "$dir/bin/rustc"
    cp "$dir/bin/rustc" "$dir/bin/miri"
    printf '#!/bin/sh\necho "miri 0.1.0 (137d1d4945 2026-11-22)"\n' > "$dir/bin/cargo-miri"
    chmod +x "$dir/bin/"*
    printf '%s\n' "$2" >> "$TEST_PROJECT/installs" ;;
  'install --locked'|'install --locked rust@1.99.1'|'install rust@1.99.1')
    flock -n "$TEST_VOLUME/projects/${WRQ_TOOLS_PROJECT-default}/.install.lock" true && { echo 'install lock missing' >&2; exit 1; }
    if [[ -f $TEST_PROJECT/list-failures ]]; then cp "$TEST_PROJECT/list-failures" "$TEST_PROJECT/failures-at-install"; fi
    if [[ $* == 'install rust@1.99.1' ]]; then printf '%s\n' rust@1.99.1 >> "$TEST_PROJECT/installs"; else printf '%s\n' "${3:-all}" >> "$TEST_PROJECT/installs"; fi
    if [[ -f $TEST_PROJECT/with-node && ${3:-} == '' ]]; then touch "$TEST_PROJECT/rust-modified"; fi
    if [[ -p $TEST_PROJECT/install-ready && ${3:-} == '' ]]; then
      printf 'ready\n' > "$TEST_PROJECT/install-ready"
      read -r _ < "$TEST_PROJECT/install-continue"
    fi
    if [[ -f $TEST_PROJECT/download-failures ]]; then
      count=$(<"$TEST_PROJECT/download-failures")
      if (( count > 0 )); then
        printf '%s\n' "$((count - 1))" > "$TEST_PROJECT/download-failures"
        echo 'rust 1.99.1 https://example.invalid/rust.tar.gz: DNS failure' >&2
        exit 1
      fi
    fi
    if [[ -f $TEST_PROJECT/download-always-fails ]]; then
      echo 'DNS failure' >&2
      exit 1
    fi
    if [[ -f $TEST_PROJECT/timeout-once ]]; then
      rm "$TEST_PROJECT/timeout-once"
      echo 'connection to static.rust-lang.org timed out' >&2
      exit 1
    fi
    [[ ! -f $TEST_PROJECT/failall ]] || exit 1
    if [[ ${3:-} == '' && -f $TEST_PROJECT/installed ]]; then exit 0; fi
    [[ ! -f $TEST_PROJECT/fail ]] || exit 1
    if [[ -f $TEST_PROJECT/repair-exec ]]; then
      for part in rustc cargo clippy rustfmt llvm-cov llvm-profdata; do test ! -f "$TEST_ROOT/.wrq-complete/rust-$part-1.99.1"; done
      rm "$TEST_PROJECT/broken-exec" "$TEST_PROJECT/repair-exec"
    fi
    dir="$TEST_ROOT/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu"
    mkdir -p "$dir/bin" "$dir/lib/rustlib/x86_64-unknown-linux-gnu/bin" "$TEST_ROOT/mise/data/installs/rust" "$TEST_ROOT/cargo/bin"
    entry="$TEST_ROOT/mise/data/installs/rust/1.99.1"
    if [[ ! -e $entry && ! -L $entry ]]; then mkdir -p "$entry"; ln -s "$TEST_ROOT/cargo/bin" "$entry/bin"; fi
    for pair in 'rustc:rustc 1.99.1 (abcdef123 2026-01-01)' 'cargo:cargo 1.99.1' 'clippy-driver:clippy 0.1.99 (abcdef1234 2026-01-01)' 'rustfmt:rustfmt 1.10.0 (abcdef1234 2026-01-01)'; do printf '#!/bin/sh\nprintf "%%s\\n" "%s"\n' "${pair#*:}" > "$dir/bin/${pair%%:*}"; chmod +x "$dir/bin/${pair%%:*}"; done
    printf '%s\n' '#!/bin/sh' 'if [ -f "$TEST_PROJECT/wrong-effective" ] && [ "${TEST_MISE_EXEC:-}" = 1 ]; then echo "cargo 9.0.0 (deadbeef0 2026-01-01)"; exit; fi' 'case "$1" in fmt) if [ -f "$TEST_PROJECT/wrong-fmt" ]; then echo "rustfmt 1.10.0 (deadbeef0 2026-01-01)"; else echo "rustfmt 1.10.0 (abcdef1234 2026-01-01)"; fi ;; clippy) if [ -f "$TEST_PROJECT/wrong-clippy" ]; then echo "clippy 0.1.99 (deadbeef0 2026-01-01)"; else echo "clippy 0.1.99 (abcdef1234 2026-01-01)"; fi ;; *) echo "cargo 1.99.1" ;; esac' > "$dir/bin/cargo"
    chmod +x "$dir/bin/cargo"
    cp "$dir/bin/rustfmt" "$dir/bin/cargo-fmt"
    cp "$dir/bin/clippy-driver" "$dir/bin/cargo-clippy"
    for tool in llvm-cov llvm-profdata; do printf '#!/bin/sh\nprintf "LLVM (http://llvm.org/):\\n  LLVM version 23-rust-1.99.1-stable\\n"\n' > "$dir/lib/rustlib/x86_64-unknown-linux-gnu/bin/$tool"; chmod +x "$dir/lib/rustlib/x86_64-unknown-linux-gnu/bin/$tool"; done
    mkdir -p "$TEST_ROOT/cargo/bin"
    if [[ ! -e $TEST_ROOT/cargo/bin/rustup ]]; then
      cat > "$TEST_ROOT/cargo/bin/rustup" <<'PROXY'
#!/bin/sh
case "${0##*/}" in
 cargo|rustc)
    # Rustup resolves a short toolchain name against the host triple.
    toolchain=${RUSTUP_TOOLCHAIN:-1.99.1}
    case "$toolchain" in
      *-x86_64-unknown-linux-gnu) ;;
      *) toolchain=$toolchain-x86_64-unknown-linux-gnu ;;
    esac
    export TEST_VIA_PROXY=1
    exec "$TEST_ROOT/rustup/toolchains/$toolchain/bin/${0##*/}" "$@" ;;
 rustup) if [ "$1" = component ]; then exec "$TEST_PROJECT/add-component" "$@"; fi; test "$1" = toolchain && test "$2" = uninstall && test "$3" = 1.99.1 && printf "uninstall\n" >> "$TEST_PROJECT/uninstalls" && rm -f "$TEST_PROJECT/installed" && rm -rf "$TEST_ROOT/rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu" ;;
esac
PROXY
      chmod +x "$TEST_ROOT/cargo/bin/rustup"
      ln -s rustup "$TEST_ROOT/cargo/bin/cargo"
      ln -s rustup "$TEST_ROOT/cargo/bin/rustc"
    fi
    if [[ ${TEST_COMPONENT_SET:-0} == 1 ]]; then
      grep -q clippy mise.lock || rm "$dir/bin/"{clippy-driver,cargo-clippy}
      grep -q rustfmt mise.lock || rm "$dir/bin/"{rustfmt,cargo-fmt}
      # In the namespace fixture Cargo must actually dispatch the installed component.
      printf '%s\n' '#!/bin/sh' 'case "$1" in fmt|clippy) exec "${0%/*}/cargo-$1" "$2" ;; *) echo "cargo 1.99.1" ;; esac' > "$dir/bin/cargo"
      if [[ ${TEST_PAUSE_COMPONENT_INSTALL:-0} == 1 ]]; then
        printf 'installing\n' >&7
        read -r -t 30 proceed <&6 && [[ $proceed == proceed ]] || exit 1
      fi
    fi
    touch "$TEST_PROJECT/installed" ;;
  *) echo "unexpected mise call: $*" >&2; exit 1 ;;
esac
