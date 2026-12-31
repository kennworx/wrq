import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const CHECK = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "../scripts/model-image-inputs-check.ts",
);
const BUILD = "RUN --mount=type=cache,target=/src/target \\\n    cargo build --release --locked --bin wrq\n";
const COPY = "COPY .wrq.toml ./\n";

function withFixture(fn) {
  fs.mkdirSync("tmp", { recursive: true });
  const root = fs.mkdtempSync(path.join("tmp", "model-image-inputs-test."));
  try {
    const source = path.join(root, "crates/wrq-manager/src/fixture.rs");
    fs.mkdirSync(path.dirname(source), { recursive: true });
    fs.writeFileSync(path.join(root, ".wrq.toml"), "");
    fs.mkdirSync(path.join(root, "docker.compose"), { recursive: true });
    const dockerfile = (kind) => path.join(root, `docker.compose/${kind}.Dockerfile`);
    for (const kind of ["model-check"]) {
      fs.writeFileSync(dockerfile(kind), `FROM rust AS wrq\nWORKDIR /src\n${COPY}${BUILD}`);
    }
    const check = () => spawnSync(process.execPath, [CHECK], { cwd: root, encoding: "utf8" });
    fn({ root, source, dockerfile, check });
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
}

test("copy after build is too late", () => {
  withFixture(({ source, dockerfile, check }) => {
    fs.writeFileSync(source, 'const INPUT: &str = include_str!("../../../.wrq.toml");\n');
    const present = check();
    assert.equal(present.status, 0, present.stderr);
    const modelCheck = dockerfile("model-check");
    fs.writeFileSync(modelCheck, fs.readFileSync(modelCheck, "utf8").replace(COPY + BUILD, BUILD + COPY));
    const late = check();
    assert.equal(late.status, 1);
    assert.match(late.stderr, /model-check\.Dockerfile wrq stage does not copy \.wrq\.toml/);
  });
});

test("test fragments do not require fixtures in the release build", () => {
  withFixture(({ root, source, check }) => {
    fs.writeFileSync(path.join(root, "fixture.md"), "");
    const testDir = path.join(path.dirname(source), "tests", "split");
    fs.mkdirSync(testDir, { recursive: true });
    fs.writeFileSync(
      path.join(testDir, "fixture.rs"),
      'const INPUT: &str = include_str!("../../../../../fixture.md");\n',
    );
    const result = check();
    assert.equal(result.status, 0, result.stderr);
  });
});

test("missing input is reported with each macro delimiter", () => {
  withFixture(({ root, source, check }) => {
    fs.writeFileSync(path.join(root, "fixture.md"), "");
    for (const [left, right] of [
      ["(", ")"],
      ["{", "}"],
      ["[", "]"],
    ]) {
      fs.writeFileSync(source, `const INPUT: &str = include_str! ${left}"../../../fixture.md"${right};\n`);
      const missing = check();
      assert.equal(missing.status, 1);
      assert.match(missing.stderr, /model-check\.Dockerfile wrq stage does not copy fixture\.md/);
    }
  });
});
