#!/usr/bin/env bash
set -euo pipefail
root=$PWD
fixture=$(mktemp -d "$root/tmp/gate-web-test.XXXXXXXX")
trap 'rm -rf "$fixture"' EXIT
mkdir -p "$fixture/ui" "$fixture/just/deps"
cp just/web.justfile "$fixture/justfile"
cp just/deps/node.version "$fixture/just/deps/"
ln -s "$root/just/scripts" "$fixture/just/scripts"
cp -r ui/{src,tests,index.html,pnpm-lock.yaml,tsconfig.json,vite.config.ts} "$fixture/ui/"
# Keep the package's test runner, but exercise only the regression test in this copy.
name='historical errors show the retention policy without an empty viewer'
jq --arg name "$name" '.scripts.test += " tests/logViewer.test.tsx -t " + ($name | @sh)' \
    ui/package.json >"$fixture/ui/package.json"
node -e '
    const fs = require("node:fs");
    const p = process.argv[1];
    const orig = fs.readFileSync(p, "utf8");
    const expected = "toBe(\"logs expired. Retention age: 123 seconds.\")";
    if (orig.split(expected).length !== 2) process.exit(1);
    fs.writeFileSync(p, orig.replace(expected, "toBe(\"deliberately broken gate fixture\")"));
' "$fixture/ui/tests/logViewer.test.tsx"

status=0
# Disable the self-check in the fixture; run the very same web step against it.
(cd "$fixture" && WRQ_CI_RUN= WRQ_CI_DEPTH=1 bash just/scripts/gate-web.sh true) >"$fixture/gate.log" 2>&1 || status=$?
report=$(bash just/scripts/ci-report.sh gate "$fixture/gate.log" "$status" 0) || :
if ((status == 0)) || ! grep -Fq 'gate web: FAILED' <<<"$report" \
    || ! grep -E '^FAIL +tests/logViewer\.test\.tsx' <<<"$report" | grep -Fq "$name"; then
    cat "$fixture/gate.log"
    printf '%s\n' "$report" >&2
    exit 1
fi
printf 'gate-web-test: broken tests/logViewer.test.tsx failed web as expected: %s\n' "$name"
