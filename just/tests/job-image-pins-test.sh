#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
bash just/scripts/mise-version-check.sh
# The image must support release binaries requiring newer glibc and Chromium on Debian 13.
grep -Eq '^FROM mirror\.gcr\.io/library/debian:trixie-slim@sha256:[0-9a-f]{64}$' docker/job.Dockerfile || { echo 'FAIL: generic image needs pinned Debian trixie on mirror.gcr.io'; exit 1; }
for package in libasound2t64 libatk-bridge2.0-0t64 libatk1.0-0t64 libatspi2.0-0t64 libcups2t64 libglib2.0-0t64; do
    grep -Fq "$package" docker/job.Dockerfile || { echo "FAIL: generic image needs $package"; exit 1; }
done
# Gate tests need procps for /usr/bin/kill.
for package in procps; do
    awk -v package="$package" '/apt-get install -y --no-install-recommends/{install=1} install && $0 ~ "(^|[[:space:]])" package "([[:space:]\\\\]|$)" {found=1} install && /&& curl/{exit !found} END {if (!found) exit 1}' docker/job.Dockerfile || { echo "FAIL: generic image needs $package"; exit 1; }
done
work="$(pwd)/tmp/job-image-pins-test"
rm -rf "$work"
mkdir -p "$work/just/scripts" "$work/just/deps" "$work/docker" "$work/.github/workflows"
cp just/scripts/{ci-pins,wrq-context}.sh "$work/just/scripts/"
printf '3.0.0\n' >"$work/just/deps/mise.version"
printf 'FROM example\n' >"$work/docker/job.Dockerfile"
printf 'name=wrq-job\ntag=old\ninputs="docker/job.Dockerfile just/deps/mise.version"\n' >"$work/just/deps/job-image"
run() { (cd "$work" && bash just/scripts/ci-pins.sh "$@"); }
run --update-job-image-tag
first="$(run --job-image-tag)"
[[ "$first" =~ ^3\.0\.0-[0-9a-f]{12}$ ]] || { echo "FAIL: invalid tag $first"; exit 1; }
[[ "$(run --job-image-tag)" = "$first" ]] || { echo 'FAIL: unstable tag'; exit 1; }
run >"$work/out"
printf 'x' >>"$work/docker/job.Dockerfile"
changed="$(run --job-image-tag)"
[[ "$first" != "$changed" ]] || { echo 'FAIL: input did not change tag'; exit 1; }
if run >"$work/out" 2>&1; then echo 'FAIL: stale tag accepted'; exit 1; fi
grep -Fq "$first" "$work/out" && grep -Fq "$changed" "$work/out" && grep -Fq 'just/deps/job-image' "$work/out" && grep -Fq -- '--update-job-image-tag' "$work/out" || { echo 'FAIL: stale tag diagnostic'; exit 1; }
run --update-job-image-tag
printf '3.0.1\n' >"$work/just/deps/mise.version"
version_changed="$(run --job-image-tag)"
[[ "$version_changed" =~ ^3\.0\.1-[0-9a-f]{12}$ && "$version_changed" != "$changed" ]] || { echo 'FAIL: mise pin did not change tag'; exit 1; }
printf '3.0.0\n' >"$work/just/deps/mise.version"
printf 'jobs:\n  test:\n    container:\n      image: localhost/wrq-job:wrong\n' >"$work/.github/workflows/test.yml"
if run >"$work/out" 2>&1; then echo 'FAIL: workflow mismatch accepted'; exit 1; fi
grep -Fq 'wrong' "$work/out" && grep -Fq 'wrq-job:current' "$work/out" && grep -Fq 'test.yml' "$work/out" || { echo 'FAIL: workflow diagnostic'; exit 1; }
printf 'jobs:\n  test:\n    container:\n      image: wrq-job:current\n' >"$work/.github/workflows/test.yml"
run >"$work/out"
printf 'jobs:\n  test:\n    container: {image: "localhost/wrq-job:wrong"}\n' >"$work/.github/workflows/test.yaml"
if run >"$work/out" 2>&1; then echo 'FAIL: inline workflow mismatch accepted'; exit 1; fi
grep -Fq 'wrong' "$work/out" && grep -Fq 'wrq-job:current' "$work/out" || { echo 'FAIL: inline workflow diagnostic'; exit 1; }
rm "$work/.github/workflows/test.yaml"
printf 'env = { CI_TAG = "wrq-job:wrong" }\n' >"$work/.wrq.toml"
if run >"$work/out" 2>&1; then echo 'FAIL: job file mismatch accepted'; exit 1; fi
grep -Fq '.wrq.toml' "$work/out" && grep -Fq 'wrq-job:wrong' "$work/out" || exit 1
rm "$work/.wrq.toml"
mkdir -p "$work/examples/mgr-host"
printf 'job_image = "wrq-job:wrong"\n' >"$work/examples/mgr-host/host.toml"
if run >"$work/out" 2>&1; then echo 'FAIL: host mismatch accepted'; exit 1; fi
grep -Fq 'examples/mgr-host/host.toml' "$work/out" && grep -Fq 'wrq-job:wrong' "$work/out" || exit 1
printf 'job_image = "docker.io/library/node:lts-trixie"\n' >"$work/examples/mgr-host/host.toml"
if run >"$work/out" 2>&1; then echo 'FAIL: legacy host image accepted'; exit 1; fi
printf 'job_image = "wrq-job:current"\n' >"$work/examples/mgr-host/host.toml"
printf '[jobs.clippy]\nenv = { CI_TAG = "1.99.1-5-amd64" }\n' >"$work/.wrq.toml"
if run >"$work/out" 2>&1; then echo 'FAIL: legacy job image accepted'; exit 1; fi
grep -Fq '.wrq.toml' "$work/out" || exit 1
printf 'jobs:\n  test:\n    container:\n      image: node:latest\n' >"$work/.github/workflows/test.yml"
if run >"$work/out" 2>&1; then echo 'FAIL: non-alias workflow image accepted'; exit 1; fi
rm "$work/.wrq.toml" "$work/examples/mgr-host/host.toml" "$work/.github/workflows/test.yml"
mkdir -p "$work/bin"
printf '%s\n' '#!/usr/bin/env bash' 'shift 2' 'if [[ "$1" = info ]]; then [[ "${FAKE_DOCKER:-}" != unreachable ]]; exit; fi' 'case "$3" in *:current) printf "%s\\n" "${ALIAS_ID:-same}" ;; *) printf "%s\\n" "${CONTENT_ID:-same}" ;; esac' >"$work/bin/docker"
chmod +x "$work/bin/docker"
PATH="$work/bin:$PATH" run --host >"$work/out"
grep -Fq 'alias points to' "$work/out" || exit 1
if ALIAS_ID=other PATH="$work/bin:$PATH" run --host >"$work/out" 2>&1; then echo 'FAIL: wrong alias accepted'; exit 1; fi
grep -Fq 'current' "$work/out" && grep -Fq "$changed" "$work/out" || exit 1
FAKE_DOCKER=unreachable PATH="$work/bin:$PATH" run --host >"$work/out"
grep -Fq 'Docker is unreachable' "$work/out" || exit 1
echo 'job-image-pins-test: derivation, stale pin and workflow checked'
