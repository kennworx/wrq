#!/bin/sh
# Historical host probes for the legacy tools layout (mise 2026.4.0).
# IMAGE must be a legacy tag. See tools-namespace-mise-test.sh for the candidate.
set -eu
if [ "$(basename "$0")" = mise ]; then
  case "${1:-} ${2:-} ${3:-}" in
    'env --json ') printf '{}\n' ;;
    'install --locked --dry-run-code') exit 1 ;;
    'install --locked ')
      if flock -n /opt/wrq/tools/.install.lock true; then
        echo 'install lock not held' >&2; exit 1
      fi
      test -f /opt/wrq/tools/mise/cache/cargo-example/1.2.3/incomplete
      test ! -e /opt/wrq/tools/mise/data/installs/cargo-example/1.2.3/partial
      test -f /opt/wrq/tools/mise/data/installs/cargo-example/2.0.0/keep
      printf 'installed\n' > /project/installed ;;
    'ls --json ') printf '{}\n' ;;
    *) echo "unexpected mise call: $*" >&2; exit 1 ;;
  esac
  exit 0
fi
if [ "${1:-}" = installer-marker ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  image=${IMAGE:-wrq-441-probe:local}
  work="$root/tmp/tools-marker-$$"
  volume="wrq-441-marker-$$"
  trap 'docker --context default volume rm "$volume" >/dev/null 2>&1 || :; rm -rf "$work"' EXIT HUP INT TERM
  mkdir -p "$work"
  : > "$work/mise.lock"
  cp "$root/just/tests/tools-install-test.sh" "$work/mise"
  chmod +x "$work/mise"
  docker --context default volume create "$volume" >/dev/null
  docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c 'mkdir -p /opt/wrq/tools/mise/cache/cargo-example/1.2.3 /opt/wrq/tools/mise/data/installs/cargo-example/1.2.3 /opt/wrq/tools/mise/data/installs/cargo-example/2.0.0; touch /opt/wrq/tools/mise/cache/cargo-example/1.2.3/incomplete /opt/wrq/tools/mise/data/installs/cargo-example/1.2.3/partial /opt/wrq/tools/mise/data/installs/cargo-example/2.0.0/keep'
  docker --context default run --rm -v "$volume:/opt/wrq/tools" -v "$work:/project" -w /project -e WRQ_TOOLS_MAX_BYTES=42949672960 \
    -v "$work/mise:/usr/local/bin/mise:ro" \
    --entrypoint bash "$image" /usr/local/bin/wrq-tools-install
  test -f "$work/installed"
  docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c 'mkdir -p /opt/wrq/tools/mise/cache/node/22 /opt/wrq/tools/mise/data/installs/node/22 /opt/wrq/tools/mise/cache/npm-playwright-core/1 /opt/wrq/tools/mise/data/installs/npm-playwright-core/1 /opt/wrq/tools/.wrq-complete; touch /opt/wrq/tools/mise/cache/node/22/incomplete /opt/wrq/tools/mise/data/installs/node/22/keep /opt/wrq/tools/mise/cache/npm-playwright-core/1/incomplete /opt/wrq/tools/mise/data/installs/npm-playwright-core/1/keep /opt/wrq/tools/.wrq-complete/playwright-chromium-1'
  docker --context default run --rm -v "$volume:/opt/wrq/tools" -v "$work:/project" -w /project -e WRQ_TOOLS_MAX_BYTES=42949672960 \
    -v "$work/mise:/usr/local/bin/mise:ro" \
    --entrypoint bash "$image" /usr/local/bin/wrq-tools-install
  docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c 'test -f /opt/wrq/tools/mise/data/installs/node/22/keep && test -f /opt/wrq/tools/mise/data/installs/npm-playwright-core/1/keep'
  docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c 'mkdir -p /opt/wrq/tools/unrelated/1.2.3; touch /opt/wrq/tools/unrelated/1.2.3/keep; rm -rf /opt/wrq/tools/mise/data/installs/cargo-example; ln -s /opt/wrq/tools/unrelated /opt/wrq/tools/mise/data/installs/cargo-example'
  if docker --context default run --rm -v "$volume:/opt/wrq/tools" -v "$work:/project" -w /project -e WRQ_TOOLS_MAX_BYTES=42949672960 \
    -v "$work/mise:/usr/local/bin/mise:ro" \
    --entrypoint bash "$image" /usr/local/bin/wrq-tools-install >"$work/symlink.log" 2>&1; then echo 'symlink accepted' >&2; exit 1; else status=$?; fi
  test "$status" = 70
  grep -F 'refusing symlink' "$work/symlink.log" >/dev/null
  docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c 'test -f /opt/wrq/tools/unrelated/1.2.3/keep'
  echo 'incomplete-marker cleanup passed'
  exit 0
fi
if [ "${1:-}" = image ]; then
  image=${IMAGE:-wrq-441-probe:local}
  docker --context default run --rm --entrypoint sh "$image" -c 'test -x /usr/local/bin/wrq-tools-install && command -v wrq-tools-install && test "$MISE_DATA_DIR" = /opt/wrq/tools/mise/data && test "$QUINT_HOME" = /opt/wrq/tools/quint'
  exit 0
fi
if [ "${1:-}" = installer-cap ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  image=${IMAGE:-wrq-441-probe:local}
  work="$root/tmp/tools-cap-$$"
  volume="wrq-441-cap-$$"
  trap 'docker --context default volume rm "$volume" >/dev/null 2>&1 || :; rm -rf "$work"' EXIT HUP INT TERM
  mkdir -p "$work"
  printf '%s\n' '{"other":[{"version":"1","active":true}]}' > "$work/tools.json"
  printf '[[tools.other]]\nversion = "1"\n[[tools."other"]]\nversion = "2"\n' > "$work/mise.lock"
  docker --context default volume create "$volume" >/dev/null
  in_volume() { docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c "$1"; }
  run_install() {
    if [ "${1:-unset}" = unset ]; then set --; else set -- -e "WRQ_TOOLS_MAX_BYTES=$1"; fi
    docker --context default run --rm -v "$volume:/opt/wrq/tools" -v "$work:/project" -w /project "$@" \
      -v "$root/just/tests/tools-recovery-fake-mise.sh:/usr/local/bin/mise:ro" \
      --entrypoint bash "$image" /usr/local/bin/wrq-tools-install
  }
  in_volume 'mkdir -p /opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1; printf data > /opt/wrq/tools/filled'
  run_install unset >"$work/warm.log" 2>&1
  run_install 1 >"$work/warm-over.log" 2>&1
  test ! -e "$work/installs"
  touch "$work/forcecold"
  if run_install unset >"$work/unset.log" 2>&1; then echo 'missing cap accepted' >&2; exit 1; else status=$?; fi
  test "$status" = 64
  grep -F WRQ_TOOLS_MAX_BYTES "$work/unset.log" >/dev/null
  if run_install bad >"$work/invalid.log" 2>&1; then echo 'invalid cap accepted' >&2; exit 1; else status=$?; fi
  test "$status" = 64
  if run_install 1 >"$work/cold.log" 2>&1; then echo 'over-cap cold install accepted' >&2; exit 1; else status=$?; fi
  test "$status" = 75
  used=$(in_volume 'du -sb --exclude=.install.lock /opt/wrq/tools' | cut -f1)
  grep -F "$used" "$work/cold.log" >/dev/null
  grep -F 'docker volume rm wrq-tools' "$work/cold.log" >/dev/null
  grep -F '1 bytes' "$work/cold.log" >/dev/null
  test ! -e "$work/installs"
  run_install 42949672960 >"$work/under.log" 2>&1
  grep -Fx all "$work/installs" >/dev/null
  test "$(grep -Fc 'warning: other is not in the completion allowlist:' "$work/under.log")" = 1
  printf '[[tools."npm:playwright-core"]]\nversion = "1.56.1"\n' > "$work/mise.lock"
  printf '%s\n' '{"npm:playwright-core":[{"version":"1.56.1","install_path":"/opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1","active":true}]}' > "$work/tools.json"
  in_volume 'mkdir -p /opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1/lib/node_modules/playwright-core /opt/wrq/tools/playwright/chromium-1194/chrome-linux; printf "{\"browsers\":[{\"name\":\"chromium\",\"revision\":\"1194\"}]}" > /opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1/lib/node_modules/playwright-core/browsers.json; printf binary > /opt/wrq/tools/playwright/chromium-1194/chrome-linux/chrome; chmod +x /opt/wrq/tools/playwright/chromium-1194/chrome-linux/chrome; touch /opt/wrq/tools/playwright/chromium-1194/INSTALLATION_COMPLETE'
  run_install 42949672960 >"$work/allowlisted.log" 2>&1
  if grep -F 'not in the completion allowlist' "$work/allowlisted.log"; then exit 1; fi
  echo 'tools cap and unknown postinstall warning passed'
  exit 0
fi
if [ "${1:-}" = installer-recovery ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  image=${IMAGE:-wrq-441-probe:local}
  work="$root/tmp/tools-recovery-$$"
  volume="wrq-441-recovery-$$"
  trap 'docker --context default volume rm "$volume" >/dev/null 2>&1 || :; rm -rf "$work"' EXIT HUP INT TERM
  mkdir -p "$work"
  printf '%s\n' '{"npm:playwright-core":[{"version":"1.56.1","install_path":"/opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1","installed":true,"active":true}]}' > "$work/tools.json"
  printf '[[tools."npm:playwright-core"]]\nversion = "1.56.1"\n[[tools."other"]]\nversion = "1"\n' > "$work/mise.lock"
  docker --context default volume create "$volume" >/dev/null
  in_volume() { docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c "$1"; }
  run_install() {
    docker --context default run --rm -v "$volume:/opt/wrq/tools" -v "$work:/project" -w /project -e WRQ_TOOLS_MAX_BYTES="${1:-42949672960}" \
      -v "$root/just/tests/tools-recovery-fake-mise.sh:/usr/local/bin/mise:ro" \
      --entrypoint bash "$image" /usr/local/bin/wrq-tools-install
  }
  in_volume 'mkdir -p /opt/wrq/tools/mise/data/installs/other/1 /opt/wrq/tools/playwright/other; touch /opt/wrq/tools/mise/data/installs/other/1/keep /opt/wrq/tools/playwright/other/keep'
  touch "$work/kill"
  if run_install >"$work/killed.log" 2>&1; then echo 'fake postinstall was not killed' >&2; exit 1; fi
  in_volume 'test -e /opt/wrq/tools/playwright/chromium-1194/chrome-linux/chrome && test ! -e /opt/wrq/tools/playwright/chromium-1194/INSTALLATION_COMPLETE'
  run_install
  in_volume 'test -f /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1 && test -f /opt/wrq/tools/mise/data/installs/other/1/keep && test -f /opt/wrq/tools/playwright/other/keep'
  grep -Fx retry "$work/installs" >/dev/null
  # The first install can grow the volume past the cap before recovery retries.
  in_volume 'rm /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1 /opt/wrq/tools/playwright/chromium-1194/INSTALLATION_COMPLETE'
  touch "$work/grow"
  retries=$(grep -c '^retry$' "$work/installs")
  if run_install 1000000 >"$work/retry-cap.log" 2>&1; then echo 'over-cap reinstall accepted' >&2; exit 1; else status=$?; fi
  test "$status" = 75
  test "$(grep -c '^retry$' "$work/installs")" = "$retries"
  grep -F '1000000 bytes' "$work/retry-cap.log" >/dev/null
  run_install 42949672960
  in_volume 'test -f /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1; rm /opt/wrq/tools/growth'
  # A different missing tool forces a cold check even with a stale record present.
  in_volume 'rm /opt/wrq/tools/playwright/chromium-1194/INSTALLATION_COMPLETE'
  touch "$work/forcecold"
  run_install
  rm "$work/forcecold"
  in_volume 'test -f /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1'
  # Cancellation after removal but before reinstall must restart the ordinary install.
  in_volume 'rm -rf /opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1 /opt/wrq/tools/playwright/chromium-1194 /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1'
  run_install
  in_volume 'test -f /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1'
  in_volume 'rm /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1 /opt/wrq/tools/playwright/chromium-1194/INSTALLATION_COMPLETE'
  touch "$work/fail"
  if run_install >"$work/fail.log" 2>&1; then echo 'second failure was accepted' >&2; exit 1; else status=$?; fi
  test "$status" = 70
  grep -F 'playwright-chromium: missing INSTALLATION_COMPLETE' "$work/fail.log" >/dev/null
  in_volume 'test ! -e /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1'
  rm "$work/fail"
  printf '%s\n' '{"npm:@informalsystems/quint":[{"version":"0.34.0","install_path":"/opt/wrq/tools/mise/data/installs/npm-informalsystems-quint/0.34.0","installed":true,"active":true}]}' > "$work/tools.json"
  printf '[[tools."npm:@informalsystems/quint"]]\nversion = "0.34.0"\n' > "$work/mise.lock"
  in_volume 'mkdir -p /opt/wrq/tools/mise/data/installs/npm-informalsystems-quint/0.34.0/lib/node_modules/@informalsystems/quint/dist/src/rust /opt/wrq/tools/quint/rust-evaluator-v0.8.0 /opt/wrq/tools/quint/other; printf "exports.QUINT_EVALUATOR_VERSION = '\''v0.8.0'\'';\n" > /opt/wrq/tools/mise/data/installs/npm-informalsystems-quint/0.34.0/lib/node_modules/@informalsystems/quint/dist/src/rust/binaryManager.js; touch /opt/wrq/tools/quint/rust-evaluator-v0.8.0/partial /opt/wrq/tools/quint/other/keep'
  run_install
  in_volume 'test -f /opt/wrq/tools/.wrq-complete/quint-evaluator-0.34.0 && test ! -e /opt/wrq/tools/quint/rust-evaluator-v0.8.0/partial && test -f /opt/wrq/tools/quint/other/keep'
  grep -Fx quint-retry "$work/installs" >/dev/null
  echo 'download recovery checks passed'
  exit 0
fi
if [ "${1:-}" = installer-quint ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  image=${IMAGE:-wrq-441-probe:local}
  work="$root/tmp/tools-quint-$$"
  volume="wrq-441-quint-$$"
  trap 'docker --context default volume rm "$volume" >/dev/null 2>&1 || :; rm -rf "$work"' EXIT HUP INT TERM
  mkdir -p "$work"
  printf '%s\n' '{"npm:@informalsystems/quint":[{"version":"0.34.0","install_path":"/opt/wrq/tools/mise/data/installs/npm-informalsystems-quint/0.34.0","installed":true,"active":true}]}' > "$work/tools.json"
  printf '[[tools."npm:@informalsystems/quint"]]\nversion = "0.34.0"\n' > "$work/mise.lock"
  docker --context default volume create "$volume" >/dev/null
  in_volume() {
    docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c "$1"
  }
  run_install() {
    docker --context default run --rm -v "$volume:/opt/wrq/tools" -v "$work:/project" -w /project -e WRQ_TOOLS_MAX_BYTES=42949672960 \
      -v "$root/just/tests/tools-install-fake-mise.sh:/usr/local/bin/mise:ro" \
      --entrypoint bash "$image" /usr/local/bin/wrq-tools-install
  }
  in_volume 'mkdir -p /opt/wrq/tools/mise/data/installs/npm-informalsystems-quint/0.34.0/lib/node_modules/@informalsystems/quint/dist/src/rust /opt/wrq/tools/quint/rust-evaluator-v0.8.0; printf "exports.QUINT_EVALUATOR_VERSION = '\''v0.8.0'\'';\n" > /opt/wrq/tools/mise/data/installs/npm-informalsystems-quint/0.34.0/lib/node_modules/@informalsystems/quint/dist/src/rust/binaryManager.js; printf binary > /opt/wrq/tools/quint/rust-evaluator-v0.8.0/quint_evaluator; chmod +x /opt/wrq/tools/quint/rust-evaluator-v0.8.0/quint_evaluator'
  run_install
  in_volume 'test -f /opt/wrq/tools/.wrq-complete/quint-evaluator-0.34.0'
  run_install
  test "$(wc -l < "$work/installs")" -eq 1
  for broken in executable directory; do
    printf '%s\n' "$broken" > "$work/broken"
    if [ "$broken" = executable ]; then target=/opt/wrq/tools/quint/rust-evaluator-v0.8.0/quint_evaluator; else target=/opt/wrq/tools/quint/rust-evaluator-v0.8.0; fi
    in_volume "rm -f /opt/wrq/tools/.wrq-complete/quint-evaluator-0.34.0; rm -rf '$target'"
    if run_install >"$work/error.log" 2>&1; then echo "$broken was accepted" >&2; exit 1; fi
    grep -F "$broken" "$work/error.log" >/dev/null
  done
  printf '{}\n' > "$work/tools.json"
  : > "$work/mise.lock"
  run_install
  echo 'quint completion records and verification passed'
  exit 0
fi
if [ "${1:-}" = installer-playwright ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  image=${IMAGE:-wrq-441-probe:local}
  work="$root/tmp/tools-playwright-$$"
  volume="wrq-441-playwright-$$"
  trap 'docker --context default volume rm "$volume" >/dev/null 2>&1 || :; rm -rf "$work"' EXIT HUP INT TERM
  mkdir -p "$work"
  printf '%s\n' '{"npm:playwright-core":[{"version":"1.55.0","install_path":"/opt/wrq/tools/mise/data/installs/npm-playwright-core/1.55.0","installed":true,"active":false},{"version":"1.56.1","install_path":"/opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1","installed":true,"active":true}]}' > "$work/tools.json"
  printf '[[tools."npm:playwright-core"]]\nversion = "1.56.1"\n' > "$work/mise.lock"
  docker --context default volume create "$volume" >/dev/null
  in_volume() {
    docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c "$1"
  }
  run_install() {
    docker --context default run --rm -v "$volume:/opt/wrq/tools" -v "$work:/project" -w /project -e WRQ_TOOLS_MAX_BYTES=42949672960 \
      -v "$root/just/tests/tools-install-fake-mise.sh:/usr/local/bin/mise:ro" \
      --entrypoint bash "$image" /usr/local/bin/wrq-tools-install
  }
  in_volume 'mkdir -p /opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1/lib/node_modules/playwright-core /opt/wrq/tools/playwright/chromium-1194/chrome-linux; printf "{\"browsers\":[{\"name\":\"chromium\",\"revision\":\"1194\"}]}" > /opt/wrq/tools/mise/data/installs/npm-playwright-core/1.56.1/lib/node_modules/playwright-core/browsers.json; printf binary > /opt/wrq/tools/playwright/chromium-1194/chrome-linux/chrome; chmod +x /opt/wrq/tools/playwright/chromium-1194/chrome-linux/chrome; touch /opt/wrq/tools/playwright/chromium-1194/INSTALLATION_COMPLETE'
  run_install
  in_volume 'test -f /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1 && test ! -e /opt/wrq/tools/.wrq-complete/playwright-chromium-1.55.0'
  run_install
  run_install
  test "$(wc -l < "$work/installs")" -eq 1
  for broken in marker executable; do
    printf '%s\n' "$broken" > "$work/broken"
    in_volume "mkdir -p /opt/wrq/tools/playwright/chromium-1194/chrome-linux; rm -f /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1; if [ '$broken' = marker ]; then rm -f /opt/wrq/tools/playwright/chromium-1194/INSTALLATION_COMPLETE; else touch /opt/wrq/tools/playwright/chromium-1194/INSTALLATION_COMPLETE; : > /opt/wrq/tools/playwright/chromium-1194/chrome-linux/chrome; fi"
    if run_install >"$work/error.log" 2>&1; then echo "$broken was accepted" >&2; exit 1; else status=$?; fi
    test "$status" = 70
    grep -F 'playwright-chromium' "$work/error.log" >/dev/null
    if [ "$broken" = marker ]; then grep -F INSTALLATION_COMPLETE "$work/error.log" >/dev/null; else grep -F executable "$work/error.log" >/dev/null; fi
    in_volume 'test ! -e /opt/wrq/tools/.wrq-complete/playwright-chromium-1.56.1'
  done
  printf '{}\n' > "$work/tools.json"
  : > "$work/mise.lock"
  run_install
  echo 'playwright completion records and verification passed'
  exit 0
fi
if [ "${1:-}" = installer ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  image=${IMAGE:-wrq-441-probe:local}
  work="$root/tmp/tools-installer-$$"
  volume="wrq-441-installer-$$"
  trap 'docker --context default volume rm "$volume" >/dev/null 2>&1 || :; rm -rf "$work"' EXIT HUP INT TERM
  mkdir -p "$work"
  test -f "$root/docker/job-image/wrq-tools-install"
  printf '[tools]\nnode = "22.14.0"\n' > "$work/mise.toml"
  docker --context default run --rm -v "$work:/project" -w /project \
    -e MISE_TRUSTED_CONFIG_PATHS=/project "$image" mise lock --platform linux-x64
  docker --context default volume create "$volume" >/dev/null
  run_install() {
    docker --context default run --rm -v "$volume:/opt/wrq/tools" \
      -v "$work:/project" -w /project -e MISE_TRUSTED_CONFIG_PATHS=/project -e WRQ_TOOLS_MAX_BYTES=42949672960 \
      --entrypoint bash "$image" /usr/local/bin/wrq-tools-install
  }
  run_install >"$work/first.log" 2>&1 & a=$!
  run_install >"$work/second.log" 2>&1 & b=$!
  wait "$a" || { cat "$work/first.log" >&2; exit 1; }
  wait "$b" || { cat "$work/second.log" >&2; exit 1; }
  installs=$(grep -h -c '^wrq-tools-install: installing' "$work/first.log" "$work/second.log" | awk '{sum += $1} END {print sum}')
  test "$installs" = 1
  grep -h '^wrq-tools-install: waiting for install lock' "$work/first.log" "$work/second.log" >/dev/null
  docker --context default run --rm -v "$volume:/opt/wrq/tools" --entrypoint sh "$image" -c 'test -f /opt/wrq/tools/.install.lock'
  run_install >"$work/warm.log" 2>&1
  if grep -q '^wrq-tools-install: installing' "$work/warm.log"; then
    echo 'warm run installed tools' >&2
    exit 1
  fi
  if docker --context default run --rm -v "$volume:/opt/wrq/tools" -v "$work:/project" -w /project -e WRQ_TOOLS_MAX_BYTES=42949672960 \
    -e MISE_TRUSTED_CONFIG_PATHS=/project -e PLAYWRIGHT_BROWSERS_PATH=/elsewhere \
    --entrypoint bash "$image" /usr/local/bin/wrq-tools-install >"$work/bad.log" 2>&1; then
    echo 'bad PLAYWRIGHT_BROWSERS_PATH accepted' >&2; exit 1
  else
    status=$?
    test "$status" = 64
    grep -F PLAYWRIGHT_BROWSERS_PATH "$work/bad.log" >/dev/null
  fi
  printf '\n[env]\nPLAYWRIGHT_BROWSERS_PATH = "/elsewhere"\n' >> "$work/mise.toml"
  if run_install >"$work/project-env.log" 2>&1; then
    echo 'project PLAYWRIGHT_BROWSERS_PATH accepted' >&2; exit 1
  else
    status=$?
    test "$status" = 64
    grep -F PLAYWRIGHT_BROWSERS_PATH "$work/project-env.log" >/dev/null
  fi
  echo 'installer cold, concurrent, warm and environment checks passed'
  exit 0
fi
if [ "${1:-}" = download-shapes ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  work="$root/tmp/tools-shapes-$$"
  trap 'rm -rf "$work"' EXIT HUP INT TERM
  mkdir -p "$work/quint/rust-evaluator-v0.8.0" "$work/playwright/chromium-1194/chrome-linux"
  printf 'binary' > "$work/quint/rust-evaluator-v0.8.0/quint_evaluator"
  chmod +x "$work/quint/rust-evaluator-v0.8.0/quint_evaluator"
  printf 'binary' > "$work/playwright/chromium-1194/chrome-linux/chrome"
  # A killed hook can leave the browser but not Playwright's completion marker.
  test ! -e "$work/playwright/chromium-1194/INSTALLATION_COMPLETE"
  : > "$work/playwright/chromium-1194/INSTALLATION_COMPLETE"
  test -s "$work/quint/rust-evaluator-v0.8.0/quint_evaluator"
  test -x "$work/quint/rust-evaluator-v0.8.0/quint_evaluator"
  test -s "$work/playwright/chromium-1194/chrome-linux/chrome"
  test -f "$work/playwright/chromium-1194/INSTALLATION_COMPLETE"
  echo 'fake download shapes passed (not installer recovery)'
  exit 0
fi
if [ "${1:-}" = runner-options ]; then
  root=$(cd "$(dirname "$0")/../.." && pwd)
  volume="wrq-441-runner-$$"
  log="$root/tmp/tools-runner-$$.log"
  trap 'docker volume rm "$volume" >/dev/null 2>&1 || :' EXIT HUP INT TERM
  docker build -t wrq-441-service:local -f "$root/just/tests/tools-runner-service.Dockerfile" "$root/just/tests"
  docker volume create "$volume" >/dev/null
  if ! docker run --rm -u 0 -v /var/run/docker.sock:/var/run/docker.sock \
    -v "$root/just/tests:/work:ro" -w /work --entrypoint /bin/forgejo-runner \
    code.forgejo.org/forgejo/runner:13.2.0 exec -W /work/tools-runner-probe.yml \
    --container-opts "-v $volume:/probe -e PROBE_VALUE=yes" >"$log" 2>&1; then
    cat "$log" >&2
    exit 1
  fi
  cat "$log"
  grep -F '| runner-options-ok' "$log" >/dev/null
  exit 0
fi
if [ "${1:-}" = pve-flock ]; then
  output=$(wrq run -f just/tests/tools-flock-job.toml tools-flock)
  printf '%s\n' "$output"
  printf '%s\n' "$output" | grep -Fx 'pve-volume-flock-excludes' >/dev/null
  exit 0
fi
if [ "${1:-}" != internal ]; then
  image=${IMAGE:-wrq-441-probe:local}
  exec docker run --rm -v "$(cd "$(dirname "$0")" && pwd)/tools-install-test.sh:/probe:ro" "$image" sh /probe internal
fi
export MISE_DATA_DIR=/work/data MISE_CACHE_DIR=/work/cache MISE_STATE_DIR=/work/state MISE_EXPERIMENTAL=1
mkdir -p /work
cd /work
printf '[tools]\nnode = "22.14.0"\n' > mise.toml
mise trust
mise lock --platform linux-x64
if mise install --locked --dry-run-code; then
  echo 'missing locked tool reported warm' >&2
  exit 1
fi
mise install --locked > /work/install.log 2>&1 &
pid=$!
i=0
marker=$MISE_CACHE_DIR/node/22.14.0/incomplete
while [ ! -f "$marker" ] && [ "$i" -lt 1000 ]; do
  if ! kill -0 "$pid" 2>/dev/null; then
    echo 'install ended before marker' >&2
    cat /work/install.log >&2
    exit 1
  fi
  sleep .01
  i=$((i + 1))
done
test -f "$marker"
echo "marker: $marker"
kill -9 "$pid"
wait "$pid" 2>/dev/null || :
test -f "$marker"
echo 'marker survives kill'
if mise install --locked --dry-run-code; then
  echo 'incomplete locked tool reported warm' >&2
  exit 1
fi
mise ls --json | jq -e '.node[0].installed == false' >/dev/null
mkdir -p "$MISE_DATA_DIR/installs/node/22.14.0"
touch "$MISE_DATA_DIR/installs/node/22.14.0/half-install-sentinel"
mise install --locked
test ! -e "$marker"
test ! -e "$MISE_DATA_DIR/installs/node/22.14.0/half-install-sentinel"
mise ls --json | jq -e '.node[0].installed == true' >/dev/null
echo 'locked retry replaced half install and removed marker'
mise install --locked --dry-run-code
echo 'warm locked query passed'

# Tool postinstall is outside mise's incomplete marker. Hold it on a FIFO,
# kill mise while its simulated download is incomplete, then query mise.
export MISE_DATA_DIR=/hook/data MISE_CACHE_DIR=/hook/cache MISE_STATE_DIR=/hook/state
mkdir -p /hook
cd /hook
printf '[tools]\nnode = { version = "22.14.0", postinstall = "sh /hook/download" }\n' > mise.toml
printf '%s\n' '#!/bin/sh' 'echo $$ > /hook/pid' 'printf partial > /hook/download.partial' 'mkfifo /hook/fifo' 'if test -f "$MISE_CACHE_DIR/node/22.14.0/incomplete"; then echo present > /hook/result; else echo absent > /hook/result; fi' 'read line < /hook/fifo' 'mv /hook/download.partial /hook/download.complete' > download
mise trust
mise lock --platform linux-x64
mise install --locked > /hook/install.log 2>&1 &
pid=$!
i=0
while [ ! -f /hook/result ] && [ "$i" -lt 6000 ]; do
  if ! kill -0 "$pid" 2>/dev/null; then cat /hook/install.log >&2; exit 1; fi
  sleep .01
  i=$((i + 1))
done
test "$(cat /hook/result)" = absent
echo 'postinstall marker absent'
kill -9 "$pid"
wait "$pid" 2>/dev/null || :
kill -9 "$(cat /hook/pid)" 2>/dev/null || :
test -f /hook/download.partial
test ! -f /hook/download.complete
test ! -f "$MISE_CACHE_DIR/node/22.14.0/incomplete"
mise ls --json | jq -e '.node[0].installed == true' >/dev/null
mise install --locked --dry-run-code
echo 'killed postinstall still reports installed'
