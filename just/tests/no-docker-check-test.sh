#!/usr/bin/env bash
# no-docker-check.sh passes on this checkout, and in a throwaway tree it fails naming each test line that reaches for a real
# Docker outside the e2e set, and lets through the e2e set, a file that holds the fake and an allowed file.
set -euo pipefail
cd "$(dirname "$0")/../.."
check="$PWD/just/scripts/no-docker-check.sh"
bash "$check" >/dev/null
mkdir -p tmp
work=$(mktemp -d ./tmp/no-docker-check-test.XXXXXX)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/just/lib" "$work/crates/a/src" "$work/crates/a/tests/support"
printf 'crates/a/src/text_tests.rs  # a socket mount, parsed\n' >"$work/just/lib/docker-text.txt"
printf 'let _ = Command::new("docker");\n' >"$work/crates/a/tests/real.rs"
printf 'fn f() {}\nlet host = "DOCKER_HOST";\n' >"$work/crates/a/src/env_tests.rs"
printf 'let _ = MockEngine::install();\nlet _ = Command::new("docker");\n' >"$work/crates/a/tests/fake.rs"
printf 'let _ = Command::new("docker");\nlet s = "/var/run/docker.sock";\n' >"$work/crates/a/tests/support/real_e2e.rs"
printf 'let s = "/var/run/docker.sock";\n' >"$work/crates/a/src/text_tests.rs"
printf 'let s = "/var/run/docker.sock";\n' >"$work/crates/a/src/lib.rs"
if bash "$check" "$work" >"$work/out" 2>&1; then
    echo 'FAIL no-docker-check: a test that runs the real docker passed'
    exit 1
fi
diff - "$work/out" <<'EOF'
error: crates/a/src/env_tests.rs:2: the Docker socket or DOCKER_HOST outside the e2e set
error: crates/a/tests/real.rs:1: a docker command without the fake, outside the e2e set
error: 2 line(s) of the gate's tests reach for a real Docker: put the test on the fake or in the e2e set
EOF
echo 'no-docker-check-test: this checkout passed; a real docker and DOCKER_HOST failed, the e2e set, the fake and an allowed file passed'
