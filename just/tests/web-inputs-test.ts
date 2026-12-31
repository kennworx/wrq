import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const CHECK = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../scripts/web-inputs-check.ts");

test("external test input requires web stage COPY", () => {
  fs.mkdirSync("tmp", { recursive: true });
  const root = fs.mkdtempSync(path.join("tmp", "web-inputs-test."));
  try {
    fs.mkdirSync(path.join(root, "ui/tests"), { recursive: true });
    fs.mkdirSync(path.join(root, "docker"), { recursive: true });
    fs.mkdirSync(path.join(root, "just/deps"), { recursive: true });
    fs.writeFileSync(path.join(root, "ui/tests/legend.test.ts"), 'readFileSync("../mdbook/development/ui-requirements.md");\n');
    fs.writeFileSync(path.join(root, "just/deps/node.version"), "22.23.5\n");
    const dockerfile = path.join(root, "docker/runner.Dockerfile");
    const baseText =
      "FROM node:22.23.5-bookworm-slim@sha256:abc AS web\n" +
      "WORKDIR /src\n" +
      "COPY just/web.justfile justfile\n" +
      "COPY ui/ ui/\n" +
      "RUN just web-test\n" +
      "FROM base AS build\n";
    fs.writeFileSync(dockerfile, baseText);

    const check = () => spawnSync(process.execPath, [CHECK, root], { encoding: "utf8" });

    const missing = check();
    assert.notEqual(missing.status, 0);
    assert.match(missing.stderr, /\.\.\/mdbook\/development\/ui-requirements\.md/);

    const good = baseText.replace(
      "RUN just web-test",
      "COPY mdbook/development/ui-requirements.md mdbook/development/ui-requirements.md\nRUN just web-test",
    );
    fs.writeFileSync(dockerfile, good);
    const ok = check();
    assert.equal(ok.status, 0, ok.stderr);

    for (const broken of [
      good.replace("22.23.5", "22.23.4"),
      good.replace("RUN just web-test", "RUN echo just web-test"),
      good.replace("RUN just web-test", "RUN pnpm test"),
      good.replace("COPY just/web.justfile justfile", "COPY other.justfile justfile"),
      baseText.replace("FROM base", "COPY mdbook/development/ui-requirements.md mdbook/development/ui-requirements.md\nFROM base"),
    ]) {
      fs.writeFileSync(dockerfile, broken);
      assert.notEqual(check().status, 0, broken);
    }
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
