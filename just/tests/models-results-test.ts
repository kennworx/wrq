import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { discover, inputs, packageModel, runConfig, table } from "../scripts/models-results.ts";

const SCRIPT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../scripts/models-results.ts");
const PROSE = "# demo\n\nA paragraph to preserve.\n\n";

function makeFixture() {
  fs.mkdirSync("tmp", { recursive: true });
  const root = fs.mkdtempSync(path.join(process.cwd(), "tmp", "models-results-test."));
  const bin = path.join(root, "bin");
  fs.mkdirSync(bin);
  const env = { ...process.env, PATH: `${bin}:${process.env.PATH}` };
  const source = path.join(root, "models/demo/demo.qnt");
  fs.mkdirSync(path.dirname(source), { recursive: true });
  fs.writeFileSync(source, "module demo {}\n");
  const results = path.join(path.dirname(source), "RESULTS.md");
  const jobFile = path.join(root, ".wrq.toml");
  fs.writeFileSync(
    jobFile,
    `[jobs.demo]
kind = "quint"
model = "models/demo/demo.qnt"
init = "init"
step = "step"
must_fail = "inv_unreached_go"
`,
  );
  const stub = (name, body) => {
    const p = path.join(bin, name);
    fs.writeFileSync(p, body);
    fs.chmodSync(p, 0o755);
  };
  stub(
    "wrq",
    `#!/bin/bash
set -eu
case "$*" in
  'config show') printf 'url = https://fake.invalid (from default)\\n';;
  'submit demo --json') printf '[{"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]\\n';;
  'wait aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa')
    if [[ \${FAIL_WAIT:-0} == 1 ]]; then exit 75; fi;;
  *) exit 10;;
esac
`,
  );
  stub(
    "curl",
    `#!/bin/bash
set -eu
url=https://fake.invalid/api/v1/jobs/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
if [[ \${!#} == "$url/log/raw" ]]; then
  if [[ \${EXPIRE_TRACE:-0} == 1 ]]; then printf '\\n410'; exit 0; fi
  printf 'State 1: <Initial predicate>\\nState 2: <Next>\\n'
  if [[ \${NO_FIGURES:-0} != 1 ]]; then
    printf '3,456 states generated, 1,200 distinct states found, 0 states left on queue.\\n'
    printf 'The depth of the complete state graph search is 9.\\n'
  fi
  printf '\\n200'
  exit 0
fi
[[ \${!#} == "$url" ]]
printf '{"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","state":"ended","outcome":"passed","expected":"%s is violated","tla":{"running_s":2,"run":{"spec_hash":"%s","config_hash":"%s"}}}\\n' \\
  "\${QUEUE_PROPERTY:-inv_unreached_go}" \\
  "\${QUEUE_SPEC_HASH:-6c41f3281a10a5458baf0e6bae4a6df60577a7ffa4eb9075516f579ab77d7414}" \\
  "\${QUEUE_CONFIG_HASH:-75cdd575e503928eb16f23a7de5c09773268372279ee8cca0f1585769da96cf2}"
`,
  );
  const recipe = (args, { failure = null, model = "demo" } = {}) => {
    const proc = spawnSync(process.execPath, [SCRIPT, ...args], {
      cwd: root,
      env,
      encoding: "utf8",
      timeout: 10_000,
    });
    if (failure) {
      assert.notEqual(proc.status, 0, proc.stdout);
      assert.ok(proc.stderr.includes(`error: models/${model}: ${failure}`), proc.stderr);
    } else {
      assert.equal(proc.status, 0, proc.stderr);
    }
    return proc.stdout;
  };
  const cleanup = () => fs.rmSync(root, { recursive: true, force: true });
  return { root, source, results, jobFile, env, stub, recipe, cleanup };
}

test("freshness checks sources, declarations, and rows", () => {
  const f = makeFixture();
  try {
    f.recipe(["--check"], { failure: "missing RESULTS.md" });
    fs.writeFileSync(f.results, PROSE);
    f.recipe(["demo"]);
    const recorded = fs.readFileSync(f.results, "utf8");
    assert.ok(recorded.startsWith(PROSE));
    assert.ok(
      recorded.includes(
        `| \`demo\` | witness \`go\` reached in 1 step ([raw trace](https://wrq.example.test/api/v1/jobs/${"a".repeat(64)}/log/raw)) | 1200 | 3456 | 9 | 2 s | \`aaaaaaaaaaaa\` |`,
      ),
      recorded,
    );
    f.recipe(["--check"]);

    fs.writeFileSync(f.results, recorded.replace("2 s", "3 s"));
    f.recipe(["--check"], { failure: "stale" });
    fs.writeFileSync(f.results, recorded);

    fs.writeFileSync(f.source, "module demo { val n = 1 }\n");
    f.recipe(["--check"], { failure: "stale" });
    fs.writeFileSync(f.source, "module demo {}\n");
    const sibling = path.join(path.dirname(f.source), "sibling.qnt");
    fs.writeFileSync(sibling, "module sibling {}\n");
    f.recipe(["--check"], { failure: "stale" });
    fs.unlinkSync(sibling);

    fs.appendFileSync(f.jobFile, 'invariants = ["inv_unreached_go"]\n');
    f.recipe(["--check"], { failure: "stale" });
  } finally {
    f.cleanup();
  }
});

test("admission requires results", () => {
  const f = makeFixture();
  try {
    fs.renameSync(path.dirname(f.source), path.join(f.root, "models/admission"));
    fs.writeFileSync(
      f.jobFile,
      fs.readFileSync(f.jobFile, "utf8").replaceAll("models/demo/", "models/admission/"),
    );
    f.recipe(["--check", "admission"], { failure: "missing RESULTS.md", model: "admission" });
  } finally {
    f.cleanup();
  }
});

test("two models only invalidate their own inputs", () => {
  const f = makeFixture();
  const prevCwd = process.cwd();
  try {
    const other = path.join(f.root, "models/other/other.qnt");
    fs.mkdirSync(path.dirname(other));
    fs.writeFileSync(other, "module other {}\n");
    const library = path.join(f.root, "library.qnt");
    fs.writeFileSync(library, "module library {}\n");
    fs.writeFileSync(f.source, 'module demo {\n  import library.* from "../../library"\n}\n');
    fs.appendFileSync(f.jobFile, '\n[jobs.other]\nkind="quint"\nmodel="models/other/other.qnt"\n');
    execFileSync("git", ["init", "-q"], { cwd: f.root });
    process.chdir(f.root);
    for (const [group, configs] of discover().entries()) {
      const hashes = configs.map(([, cfg, job]) => packageModel(group, cfg, job));
      const name = configs[0][0];
      const row = `| \`${name}\` | passes | 1 | 1 | 1 | 1 s | \`aaaaaaaaaaaa\` |\n`;
      fs.writeFileSync(path.join(group, "RESULTS.md"), PROSE + table(inputs(configs, hashes), row, ["a".repeat(64)]));
    }
    process.chdir(prevCwd);
    f.recipe(["--check"]);
    fs.writeFileSync(other, "module other { val n = 1 }\n");
    f.recipe(["--check", "demo"]);
    fs.writeFileSync(library, "module library { val n = 1 }\n");
    f.recipe(["--check", "demo"], { failure: "stale" });
    fs.unlinkSync(library);
    f.recipe(["--check", "demo"], { failure: "undeclared import" });
  } finally {
    process.chdir(prevCwd);
    f.cleanup();
  }
});

test("git inventory ignores untracked scratch", () => {
  const f = makeFixture();
  try {
    execFileSync("git", ["init", "-q", f.root]);
    fs.writeFileSync(path.join(f.root, ".gitignore"), "scratch.qnt\n");
    fs.writeFileSync(path.join(f.root, "scratch.qnt"), "module scratch {}\n");
    fs.writeFileSync(f.results, PROSE);
    f.recipe(["demo"]);
    f.recipe(["--check", "demo"]);
  } finally {
    f.cleanup();
  }
});

test("job package mismatch keeps previous results", () => {
  const f = makeFixture();
  try {
    fs.writeFileSync(f.results, PROSE);
    f.env.QUEUE_SPEC_HASH = "wrong-package";
    f.recipe(["demo"], { failure: "demo: queue input hashes do not match" });
    assert.equal(fs.readFileSync(f.results, "utf8"), PROSE);
  } finally {
    f.cleanup();
  }
});

test("wait timeout replays same submitted job", () => {
  const f = makeFixture();
  const prevCwd = process.cwd();
  const prevPath = process.env.PATH;
  try {
    process.chdir(f.root);
    process.env.PATH = f.env.PATH;
    const group = "models/demo";
    const [name, cfg, job] = discover().get(group)[0];
    const hashes = packageModel(group, cfg, job);
    const waits = [];
    const timeoutOnce = (bin, args, opts) => {
      if (bin === "wrq" && args[0] === "wait") {
        waits.push([bin, ...args]);
        if (waits.length === 1) {
          return { status: null, error: Object.assign(new Error("timeout"), { code: "ETIMEDOUT" }) };
        }
      }
      return spawnSync(bin, args, opts);
    };
    const [, recordedId] = runConfig("https://fake.invalid", name, cfg, job, hashes, new Map(), timeoutOnce);
    assert.equal(recordedId, "a".repeat(64));
    assert.equal(waits.length, 2);
  } finally {
    process.env.PATH = prevPath;
    process.chdir(prevCwd);
    f.cleanup();
  }
});

test("expired witness reuses verified row only", () => {
  const f = makeFixture();
  try {
    fs.writeFileSync(f.results, PROSE);
    f.recipe(["demo"]);
    const recorded = fs.readFileSync(f.results, "utf8");
    f.env.EXPIRE_TRACE = "1";
    f.recipe(["demo"]);
    assert.equal(fs.readFileSync(f.results, "utf8"), recorded);
    fs.writeFileSync(f.results, recorded.replace("1 step", "2 steps"));
    f.recipe(["demo"], { failure: "demo:" });
  } finally {
    f.cleanup();
  }
});

test("expired violation reuses verified row only", () => {
  const f = makeFixture();
  const prevCwd = process.cwd();
  try {
    fs.writeFileSync(
      f.jobFile,
      fs.readFileSync(f.jobFile, "utf8").replace("inv_unreached_go", "inv_bad"),
    );
    process.chdir(f.root);
    const group = "models/demo";
    const [, cfg, job] = discover().get(group)[0];
    const [, configHash] = packageModel(group, cfg, job);
    process.chdir(prevCwd);
    f.env.QUEUE_CONFIG_HASH = configHash;
    f.env.QUEUE_PROPERTY = "inv_bad";
    fs.writeFileSync(f.results, PROSE);
    f.env.EXPIRE_TRACE = "1";
    f.recipe(["demo"], { failure: "demo: expired raw trace" });
    assert.equal(fs.readFileSync(f.results, "utf8"), PROSE);

    f.env.EXPIRE_TRACE = "0";
    f.recipe(["demo"]);
    const recorded = fs.readFileSync(f.results, "utf8");
    assert.ok(recorded.includes("fails as headed (`inv_bad`) ([raw trace]"));
    f.env.EXPIRE_TRACE = "1";
    f.recipe(["demo"]);
    assert.equal(fs.readFileSync(f.results, "utf8"), recorded);

    const edited = recorded.replace("2 s", "3 s");
    fs.writeFileSync(f.results, edited);
    f.recipe(["demo"], { failure: "demo: expired raw trace" });
    assert.equal(fs.readFileSync(f.results, "utf8"), edited);
  } finally {
    process.chdir(prevCwd);
    f.cleanup();
  }
});

test("missing figures are not zero", () => {
  const f = makeFixture();
  try {
    fs.writeFileSync(f.results, PROSE);
    f.env.NO_FIGURES = "1";
    f.recipe(["demo"]);
    assert.ok(fs.readFileSync(f.results, "utf8").includes(" | — | — | — | 2 s | "));
  } finally {
    f.cleanup();
  }
});

test("unexpected end keeps previous results", () => {
  const f = makeFixture();
  try {
    fs.writeFileSync(f.results, PROSE);
    f.recipe(["demo"]);
    const recorded = fs.readFileSync(f.results, "utf8");
    f.env.FAIL_WAIT = "1";
    f.recipe(["demo"], { failure: `demo: ${"a".repeat(64)} did not end as headed` });
    assert.equal(fs.readFileSync(f.results, "utf8"), recorded);
  } finally {
    f.cleanup();
  }
});

test("per-model job file passes -f and preserves hashes", () => {
  const f = makeFixture();
  try {
    fs.unlinkSync(f.jobFile);
    fs.writeFileSync(
      path.join(path.dirname(f.source), ".wrq.toml"),
      `[jobs.demo]
kind = "quint"
model = "demo.qnt"
init = "init"
step = "step"
must_fail = "inv_unreached_go"
`,
    );
    f.stub(
      "wrq",
      `#!/bin/bash
set -eu
case "$*" in
  'config show') printf 'url = https://fake.invalid (from default)\\n';;
  'submit -f models/demo/.wrq.toml demo --json')
    printf '[{"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]\\n';;
  'wait aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa') ;;
  *) exit 10;;
esac
`,
    );
    fs.writeFileSync(f.results, PROSE);
    f.recipe(["demo"]);
    f.recipe(["--check", "demo"]);
  } finally {
    f.cleanup();
  }
});
