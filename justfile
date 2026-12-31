mod ci 'just/ci.justfile'
import 'just/tla.justfile'
import 'just/web.justfile'

# Build the page and serve the fixture API using local Docker.
dev:
    @bash just/scripts/dev.sh dev

# Capture queue, job, hosts and ended jobs at narrow and wide widths using local Docker.
shots:
    @bash just/scripts/dev.sh shots

# Build and operate the runner on the configured Docker host.
runner-image tag:
    bash just/scripts/runner.sh image {{ quote(tag) }}

# Queue a fresh runner image build and runtime smoke check of HEAD; print the job id.
runner-image-smoke:
    @bash just/scripts/runner-image-smoke.sh

# Switch the combined service to a build of HEAD without stopping jobs.
[positional-arguments]
runner-deploy *args:
    bash just/scripts/runner.sh deploy "$@"

runner-up:
    bash just/scripts/runner.sh up

# Restart the local Quadlet with admission held; for a pool pass its manager context and container.
[positional-arguments]
runner-restart *args:
    bash just/scripts/runner.sh restart "$@"

runner-down:
    bash just/scripts/runner.sh down

# Say whether the runner would start after a host restart (exit 0 if so).
runner-status:
    bash just/scripts/runner.sh status

# Remove wrq-labelled Docker objects nothing uses and older than N days (default 2); --dry-run lists them.
[positional-arguments]
docker-clean *args:
    @bash just/scripts/docker-clean.sh "$@"

# Build the unified TLA+ and Quint model-checking image on the CI Docker host; jars are checksum-pinned.
model-check-image jars="":
    bash just/scripts/model-check-image.sh {{ quote(jars) }}

# cargo-crap file excludes (globs are workspace-relative). Test code is not
# subject to the CRAP/coverage gates: integration tests (`**/tests/**`), split-out
# unit-test modules (`**/*_tests.rs`), examples and benches. NOTE: `**/main.rs` is
# deliberately NOT excluded — `main` is covered end-to-end by the integration tests
# that spawn the built binary (see the seed crate's tests/cli.rs), which is exactly
# the coverage the per-function floor expects.
crap_excludes := "--exclude '**/tests/**' --exclude '**/examples/**' --exclude '**/benches/**' --exclude '**/*_tests.rs' --exclude 'crates/wrq-api/src/generated/**' --exclude 'just/**'"

# CRAP threshold read straight from.cargo-crap.toml (the same source cargo-crap
# uses), so the gate predicate can't drift from the report. Falls back to 30.
# NB: extract only the value's first integer — a stray `s/[^0-9]+//g` would
# concatenate digits from trailing comments (`threshold = 25 # was 30` → 2530).
crap_threshold := shell("v=$(sed -nE 's/^threshold[[:space:]]*=[[:space:]]*([0-9]+).*/\\1/p' .cargo-crap.toml 2>/dev/null | head -n1); echo ${v:-30}")

# Per-function line-coverage floor (percent).
cov_floor := "90"

# Shared preamble for the coverage recipes (interpolated as `{{ cov_setup }}`):
# ensure./tmp exists, and on toolchains whose rustc lacks llvm-tools (e.g. Homebrew
# rust) point cargo-llvm-cov at a standalone llvm-profdata/llvm-cov if one is on PATH.
cov_setup := '''mkdir -p tmp
. just/scripts/ci-step.sh
. just/scripts/ci-tools.sh
if command -v llvm-profdata >/dev/null 2>&1; then
  export LLVM_COV="$(command -v llvm-cov)"
  export LLVM_PROFDATA="$(command -v llvm-profdata)"
fi'''

# List available recipes.
default:
    @just --list

# Install the wrq client from this tree into ~/.cargo/bin.
install:
    WRQ_BUILD_ID="$(git rev-parse --short HEAD)" cargo install --path crates/wrq-cli --locked --force

# Run the CLI, e.g. `just run --name Ada`.
run *args:
    @cargo run --quiet -- {{ args }}

# Run tests with nextest.
[positional-arguments]
test *args:
    #!/usr/bin/env bash
    set -euo pipefail
    {{ cov_setup }}
    step compile-and-test run_nextest cargo nextest run --workspace "$@"

# Run the Linux x86-64 e2e tests on a disposable WRQ_TEST_DOCKER_CONTEXT and clean up afterward.
[positional-arguments]
e2e *args:
    @bash just/scripts/e2e.sh "$@"

# Check the installer against real locked Rust components in a disposable tools directory.
e2e-rust-components candidate_lock:
    bash just/tests/e2e-rust-components-test.sh {{ quote(candidate_lock) }}

# Generate the API contract with the pinned TypeSpec tools.
api:
    @bash just/scripts/api.sh

# Lint the workspace (pedantic + strict).
clippy:
    #!/usr/bin/env bash
    set -euo pipefail
    . just/scripts/ci-step.sh
    step clippy cargo clippy --workspace --all-targets

# Format all code (run last).
fmt:
    cargo fmt --all

# **In the gate because nothing else can see this fail.** Broken intra-doc links, a `[`Name`]`
# pointing at a type that was renamed, a code fence rustdoc tries to compile — none of it stops
# `cargo build`, `clippy` or the tests, so a doc rots silently between the times somebody happens to
# run `cargo doc` by hand.
#
# **`--document-private-items` earns its place the moment a library crate appears**, and not
# before. The seed is a single binary, where rustdoc has no public API to narrow to and documents
# everything anyway — measured, by breaking a link on a private `fn` and watching the run fail
# with the flag and without it alike. A library is the opposite: rustdoc skips private items
# unless asked, so prose hanging off private modules goes unchecked and its links rot behind a
# green gate. The flag is here from the start so that growing a `lib.rs` does not quietly narrow
# what this recipe covers.
#
# `-D warnings` rather than reading the output: rustdoc's warnings are the whole signal, and a check
# whose result has to be eyeballed is one that passes on a busy day.
#
# `[doc]` rather than letting the comment above serve: `just --list` shows only the *last*
# comment line, so a multi-paragraph rationale renders as a sentence fragment.
[doc("Check the docs build with no warnings.")]
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items

# Generate a CRAP report.
crap:
    #!/usr/bin/env bash
    set -euo pipefail
    {{ cov_setup }}
    cargo llvm-cov --workspace --lcov --output-path tmp/lcov.info
    cargo crap --lcov tmp/lcov.info {{ crap_excludes }}

# Gate CRAP against the committed baseline.
crap-ci:
    #!/usr/bin/env bash
    set -euo pipefail
    {{ cov_setup }}
    # Reuse an already-collected tmp/lcov.info when REUSE_LCOV is set (see `gate`).
    if [ -z "${REUSE_LCOV:-}" ]; then
        cargo llvm-cov --workspace --lcov --output-path tmp/lcov.info
    fi
    cargo crap --lcov tmp/lcov.info {{ crap_excludes }} \
        --baseline .cargo-crap.json --format json --output tmp/crap-delta.json
    BAD=$(jq --argjson t {{ crap_threshold }} \
        '[.entries[] | select(.status == "regressed" or (.status == "new" and .crap > $t))] | length' \
        tmp/crap-delta.json)
    if [ "$BAD" -gt 0 ]; then
        echo "CRAP gate FAILED: $BAD offending entries (regressed or new-over-threshold)"
        jq --argjson t {{ crap_threshold }} \
            '.entries | map(select(.status == "regressed" or (.status == "new" and .crap > $t))) | sort_by(-.crap) | .[] | {status, function, file, line, crap, cyclomatic, coverage}' \
            tmp/crap-delta.json
        exit 1
    fi
    echo "CRAP gate PASSED: no regressions, no new over-threshold functions"

# Queue the short Quint typecheck and simulation job.
models:
    wrq run models

[private]
models-check:
    bash just/tests/models-retry-test.sh
    bash just/scripts/models.sh

# Queue native model checks and wait for their outcomes.
models-deep:
    bash just/scripts/models-deep.sh

# Record each model configuration's last queue outcome.
models-results model=".":
    node just/scripts/models-results.ts -- {{ quote(model) }}

# Run the web and workspace checks in parallel.
gate:
    @bash just/scripts/gate-web.sh just gate-core

[private]
gate-core:
    #!/usr/bin/env bash
    set -euo pipefail
    {{ cov_setup }}
    # Run Stage 1 as two balanced tracks (~4 cores each = 8 cores total, avoiding
    # oversubscription): Track A runs Rust `clippy` + `doc` (`CARGO_BUILD_JOBS=4`),
    # while Track B runs fast checks, parallel `models` + `api-fresh`, and `checks`
    # (`WRQ_CHECKS_JOBS=4`). Each track buffers output and replays contiguously for
    # `ci-report.awk` before Stage 2 (`compile-and-test`) claims all 8 cores / 8 GiB.
    stage1_non_rust() {
        step lock bash just/scripts/lock-check.sh || return
        step openspec bash just/scripts/openspec-check.sh || return
        step no-docker bash just/scripts/no-docker-check.sh || return
        step web-inputs node just/scripts/web-inputs-check.ts || return
        step model-image-inputs node just/scripts/model-image-inputs-check.ts || return
        step api-generated bash just/scripts/api-generated-check.sh || return
        (WRQ_MODELS_JOBS=3 step models just models-check && step models-results node just/scripts/models-results.ts --check) >tmp/gate-models.log 2>&1 &
        local m_pid=$!
        (step api-fresh bash just/scripts/api-fresh-check.sh) >tmp/gate-api-fresh.log 2>&1 &
        local a_pid=$!
        local m_st=0 a_st=0
        wait "$m_pid" || m_st=$?
        wait "$a_pid" || a_st=$?
        cat tmp/gate-models.log
        cat tmp/gate-api-fresh.log
        if [ "$m_st" -ne 0 ]; then return "$m_st"; fi
        if [ "$a_st" -ne 0 ]; then return "$a_st"; fi
        if [ -n "${WRQ_CI_RUN:-}" ]; then
            WRQ_CHECKS_JOBS=4 step checks bash just/scripts/ci-checks.sh || return
        fi
    }
    stage1_rust_lint() {
        if [ -n "${WRQ_CI_RUN:-}" ]; then
            CARGO_BUILD_JOBS=4 just clippy || return
        fi
        CARGO_BUILD_JOBS=4 step doc just doc
    }
    (stage1_non_rust) >tmp/gate-non-rust.log 2>&1 &
    p_non_rust=$!
    (stage1_rust_lint) >tmp/gate-rust-lint.log 2>&1 &
    p_lint=$!
    s_non_rust=0 s_lint=0
    wait "$p_non_rust" || s_non_rust=$?
    wait "$p_lint" || s_lint=$?
    cat tmp/gate-non-rust.log
    cat tmp/gate-rust-lint.log
    if [ "$s_non_rust" -ne 0 ]; then exit "$s_non_rust"; fi
    if [ "$s_lint" -ne 0 ]; then exit "$s_lint"; fi
    # A FULL clean, profraw and instrumented objects both, which costs a
    # recompile and is not optional.
    #
    # Dropping only the profraw is not enough, and the way it fails is a trap.
    # `llvm-cov report` merges every instrumented object it finds, including
    # ones an earlier build left behind — and those carry the LINE TABLE they
    # were compiled with. After any edit that shifts lines, coverage is
    # attributed to where code USED to be, so the report blames comments,
    # blank lines, and `impl` headers, and functions nobody touched drop below
    # the floor. The tell is one function reported at several different line
    # numbers in tmp/lcov.info:
    #
    # grep -E '^FN:[0-9]+,.*<name>$' tmp/lcov.info | cut -d, -f1 | sort -u
    #
    # More than one line there means the report is measuring a mix of builds.
    # (`clean --workspace --profraw-only` also warns the flags conflict.)
    build_and_test() {
        cargo llvm-cov clean --workspace || return
        RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-D warnings" LLVM_PROFILE_FILE_NAME='wrq-%p-%m.profraw' run_nextest cargo llvm-cov nextest --workspace --profile limits --no-fail-fast --no-report
    }
    check_crap() {
        local target_dir
        target_dir=$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory) || return
        target_dir=${CARGO_LLVM_COV_TARGET_DIR:-$target_dir/llvm-cov-target}
        bash just/scripts/coverage-profiles.sh "$target_dir" || return
        cargo llvm-cov report --lcov --output-path tmp/lcov.info && REUSE_LCOV=1 just crap-ci
    }
    # No test of the gate reaches a real Docker: the tests run the fake Docker, a leak fails the test that
    # made it, and the gate's container has no socket. `just e2e` runs the tests that need a real one.
    step compile-and-test build_and_test
    step crap check_crap
    step coverage env REUSE_LCOV=1 just coverage

# Regenerate the committed CRAP baseline.
crap-baseline:
    #!/usr/bin/env bash
    set -euo pipefail
    {{ cov_setup }}
    cargo llvm-cov --workspace --lcov --output-path tmp/lcov.info
    cargo crap --lcov tmp/lcov.info {{ crap_excludes }} \
        --format json --output tmp/crap-full.json
    WS_ROOT="$(pwd)"
    # Paths are made workspace-relative on the way in, diagnostics included.
    # cargo-crap 0.4+ reports the files it saw in LCOV but did not analyze, by
    # absolute path — committing that would put a developer's home directory in
    # the repo and churn the baseline on every machine that regenerates it.
    jq --argjson t {{ crap_threshold }} --arg ws "$WS_ROOT/" \
        '.entries |= (map(select(.crap > $t)) | map(.file |= sub("^" + $ws; "")))
         | if has("diagnostics") then
               .diagnostics.lcov_only.examples |= map(sub("^" + $ws; ""))
             | .diagnostics.source_only.examples |= map(sub("^" + $ws; ""))
           else . end' \
        tmp/crap-full.json > .cargo-crap.json
    echo "Wrote .cargo-crap.json with $(jq '.entries | length' .cargo-crap.json) over-threshold entries"

# Check the per-function coverage floor.
coverage:
    #!/usr/bin/env bash
    set -euo pipefail
    # GOTCHA: cargo-crap's `coverage` column is a PERCENTAGE (0-100), not a
    # fraction — the predicate is `.coverage < 90`, NOT `< 0.90` (which would
    # test 0.9% and pass everything).
    {{ cov_setup }}
    if [ -z "${REUSE_LCOV:-}" ]; then
        cargo llvm-cov clean --workspace
        LLVM_PROFILE_FILE_NAME='wrq-%p-%m.profraw' cargo llvm-cov nextest --workspace --profile limits --no-fail-fast --no-report
        target_dir=$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory)
        target_dir=${CARGO_LLVM_COV_TARGET_DIR:-$target_dir/llvm-cov-target}
        bash just/scripts/coverage-profiles.sh "$target_dir"
        cargo llvm-cov report --lcov --output-path tmp/lcov.info >/dev/null
    fi
    cargo crap --lcov tmp/lcov.info {{ crap_excludes }} --format json --output tmp/crap-now.json >/dev/null
    UNDER=$(jq --argjson f {{ cov_floor }} -r '[.entries[]|select(.coverage<$f)]|length' tmp/crap-now.json)
    if [ "$UNDER" -gt 0 ]; then
        echo "Coverage floor FAILED: $UNDER function(s) below {{ cov_floor }}%"
        jq --argjson f {{ cov_floor }} -r '.entries[]|select(.coverage<$f)|"  \(.coverage)%  \(.function)  [\(.file|sub(".*/";""))]"' tmp/crap-now.json | sort -n
        exit 1
    fi
    echo "Coverage floor PASSED: every function ≥{{ cov_floor }}% line coverage"

# Fail when any hand-written Rust source file exceeds 30k.
large-files:
    #!/usr/bin/env bash
    set -euo pipefail
    found=$(find crates -type f -name '*.rs' -not -path '*/target/*' -not -path '*/generated/*' -size +30k || true)
    if [ -z "$found" ]; then
        echo "(no source files over 30k)"
    else
        echo "$found" | xargs wc -lc | grep -v ' total$' | sort -rnk2 \
            | awk '{printf "  %6s lines  %7.1f KB  %s\n",$1,$2/1024,$3}'
        exit 1
    fi

# Validate architecture/*.c4 with LikeC4 and update Mermaid blocks in mdbook/reference/architecture.md.
# Modes: `just architecture` (update), `check` (verify freshness), `ui` (live viewer), `build` (static UI).
architecture mode="":
    #!/usr/bin/env bash
    set -euo pipefail
    [ -z "{{ mode }}" ] || [ "{{ mode }}" = check ] || [ "{{ mode }}" = ui ] || [ "{{ mode }}" = build ] \
        || { echo "use: just architecture [check|ui|build]" >&2; exit 1; }
    if likec4 --version >/dev/null 2>&1; then
        likec4_cmd=(likec4)
    else
        likec4_cmd=(mise x npm:likec4@1.62.0 -- likec4)
    fi
    if [ "{{ mode }}" = "ui" ]; then
        exec "${likec4_cmd[@]}" start --no-use-dot architecture
    fi
    if [ "{{ mode }}" = "build" ]; then
        rm -rf tmp/architecture-ui
        exec "${likec4_cmd[@]}" build --no-use-dot --no-build-webcomponent architecture -o tmp/architecture-ui
    fi
    "${likec4_cmd[@]}" validate architecture
    rm -rf tmp/architecture && mkdir -p tmp/architecture
    "${likec4_cmd[@]}" gen mermaid --no-use-dot architecture -o tmp/architecture
    page="mdbook/reference/architecture.md"
    for view in index containers networking manager runner; do
        mmd="tmp/architecture/${view}.mmd"
        if [ ! -f "$mmd" ]; then
            echo "architecture: missing generated $mmd" >&2
            exit 1
        fi
        begin="<!-- generated:begin architecture-${view} -->"
        end="<!-- generated:end architecture-${view} -->"
        out="tmp/architecture/${view}.page.md"
        awk -v begin="$begin" -v end="$end" -v mmd="$mmd" '
            $0 == begin {
                print
                print "```mermaid"
                while ((getline line < mmd) > 0) print line
                close(mmd)
                print "```"
                skip = 1
                next
            }
            $0 == end { skip = 0; print; next }
            !skip { print }
        ' "$page" > "$out"
        if [ "{{ mode }}" = "check" ]; then
            if ! diff -u "$page" "$out" >/dev/null; then
                echo "architecture: $page block architecture-${view} is stale; run just architecture" >&2
                exit 1
            fi
        else
            mv "$out" "$page"
        fi
    done

# Download the JUnit XML artifacts from the latest completed GitHub Docs & Architecture run.
ci-junit dest="tmp/ci-junit" branch="main":
    #!/usr/bin/env bash
    set -euo pipefail
    rm -rf "{{ dest }}" && mkdir -p "{{ dest }}"
    run_id=$(gh run list --workflow pages.yml --branch "{{ branch }}" --status completed --limit 1 --json databaseId --jq '.[0].databaseId')
    if [ -z "$run_id" ] || [ "$run_id" = "null" ]; then
        echo "error: no completed pages.yml run found on branch '{{ branch }}'" >&2
        exit 1
    fi
    gh run download "$run_id" --name junit --dir "{{ dest }}"

# Check requirement markers, verify links, and C4 ownership with anchr.
anchr-check *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if anchr --version >/dev/null 2>&1; then
        exec anchr check {{ args }}
    else
        exec mise x github:martynovs/anchr@0.3.0 -- anchr check {{ args }}
    fi

# Check book paragraphs, including list items and block quotes.
mdbook-lint:
    mise x vale@3.25.1 -- vale --no-global --config=.vale/vale.ini --output=line mdbook

# Integration targets already use their file paths. Unit tests also use #[path] and include!.
book_evidence := '''
anchr_cmd="anchr mdbook"
if [[ -n $junit ]]; then
    mkdir -p tmp
    evidence=$(mktemp -d "$PWD/tmp/anchr-XXXXXXXX")
    trap 'rm -rf "$evidence"' EXIT
    report() {
        if anchr --version >/dev/null 2>&1; then
            anchr report --json
        else
            mise x github:martynovs/anchr@0.3.0 -- anchr report --json
        fi
    }
    report | jq -r '.requirements[].links[] | select(.file | contains("/src/") and endswith(".rs")) | [.test.binary, .test.name, .file] | @tsv' \
        | python3 just/scripts/anchr-junit.py "$junit" "$evidence"
    # mdBook splits preprocessor commands with shlex, including paths under $PWD.
    anchr_cmd="anchr mdbook --junit $(jq -nr --arg path "$evidence" '$path | @sh')"
fi
'''

# Build the mdBook into tmp/mdbook (optionally passing junit=<path> for test outcomes).
mdbook dest="tmp/mdbook" junit="": mdbook-lint
    #!/usr/bin/env bash
    set -euo pipefail
    junit={{ quote(junit) }}
    {{ book_evidence }}
    dest="$PWD"/{{ quote(dest) }}
    run_build() {
        [ -f mdbook/pele.global.js ] || mdbook-pele install mdbook
        MDBOOK_PREPROCESSOR__ANCHR__COMMAND="$anchr_cmd" \
            mdbook build mdbook --dest-dir "$dest"
    }
    if anchr --version >/dev/null 2>&1 && mdbook-pele --version >/dev/null 2>&1 && mdbook-termlink supports html >/dev/null 2>&1; then
        run_build
    else
        mise x github:martynovs/anchr@0.3.0 github:ld3z/mdbook-pele@0.1.2 "cargo:https://github.com/martynovs/mdbook-termlink@rev:5f789905e739c3321a42b08c469e5eb01d67caef" -- bash -c '
            set -euo pipefail
            [ -f mdbook/pele.global.js ] || mdbook-pele install mdbook
            MDBOOK_PREPROCESSOR__ANCHR__COMMAND="$1" \
                mdbook build mdbook --dest-dir "$2"
        ' _ "$anchr_cmd" "$dest"
    fi

# Serve the mdBook locally.
mdbook-serve junit="": mdbook-lint
    #!/usr/bin/env bash
    set -euo pipefail
    junit={{ quote(junit) }}
    {{ book_evidence }}
    if anchr --version >/dev/null 2>&1 && mdbook-pele --version >/dev/null 2>&1 && mdbook-termlink supports html >/dev/null 2>&1; then
        [ -f mdbook/pele.global.js ] || mdbook-pele install mdbook
        MDBOOK_PREPROCESSOR__ANCHR__COMMAND="$anchr_cmd" \
            mdbook serve mdbook --open
    else
        mise x github:martynovs/anchr@0.3.0 github:ld3z/mdbook-pele@0.1.2 "cargo:https://github.com/martynovs/mdbook-termlink@rev:5f789905e739c3321a42b08c469e5eb01d67caef" -- bash -c '
            set -euo pipefail
            [ -f mdbook/pele.global.js ] || mdbook-pele install mdbook
            MDBOOK_PREPROCESSOR__ANCHR__COMMAND="$1" \
                mdbook serve mdbook --open
        ' _ "$anchr_cmd"
    fi

# Clear files from./tmp. Careful:./tmp also holds scratch that is worth keeping while a task is open.
tmp:
    @mkdir -p tmp
    @find tmp -maxdepth 1 -type f -delete
